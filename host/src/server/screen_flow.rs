use super::{watch, Arc, ScreenFrame, ScreenQualityPreset, VecDeque};
use crate::screen_stream::{DesktopStream, ScreenStreamConfig};

const SCREEN_MAX_IN_FLIGHT_NATIVE: usize = 2;
const SCREEN_MAX_IN_FLIGHT_SCALED: usize = 3;
const SCREEN_ACK_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1200);

pub(super) struct ScreenFlowControl {
    regions: bool,
    detail: bool,
    applied: Option<u32>,
    region_sent: Option<u32>,
    enabled: bool,
    max_in_flight: usize,
    pending: VecDeque<(u32, std::time::Instant)>,
}

impl Default for ScreenFlowControl {
    fn default() -> Self {
        Self {
            enabled: false,
            regions: false,
            detail: false,
            applied: None,
            region_sent: None,
            max_in_flight: SCREEN_MAX_IN_FLIGHT_NATIVE,
            pending: VecDeque::new(),
        }
    }
}

impl ScreenFlowControl {
    pub(super) fn configure(&mut self, enabled: bool, config: ScreenStreamConfig, latest: bool) {
        let was_detail = self.detail;
        self.enabled = enabled;
        self.regions = enabled && config.desktop == DesktopStream::Regions;
        self.detail = enabled && matches!(config.desktop, DesktopStream::Detail(_));
        self.max_in_flight = if latest {
            1
        } else {
            match config.preset {
                ScreenQualityPreset::Native => SCREEN_MAX_IN_FLIGHT_NATIVE,
                ScreenQualityPreset::Hd
                | ScreenQualityPreset::Balanced
                | ScreenQualityPreset::Eco => SCREEN_MAX_IN_FLIGHT_SCALED,
            }
        };
        // A pan can change bounds faster than a slow viewer can decode.
        // Keep outstanding ACKs across these updates to bound the backlog.
        if !was_detail || !self.detail {
            self.clear();
        }
    }

    pub(super) fn clear(&mut self) {
        self.pending.clear();
        self.applied = None;
        self.region_sent = None;
    }

    // A second viewer can join before the capture thread has switched back
    // to the shared full image. Never send the cached crop to a legacy viewer.
    pub(super) fn accepts(&self, frame: &ScreenFrame) -> bool {
        self.detail || !frame.is_detail()
    }

    pub(super) fn next_bytes<'a>(&mut self, frame: &'a ScreenFrame) -> &'a [u8] {
        // A region can only modify the latest image this viewer confirmed.
        // A skipped, outstanding or stale frame must never become a reference.
        let region = frame.region.as_ref().filter(|patch| {
            self.regions && self.pending.is_empty() && self.applied == Some(patch.base)
        });
        self.region_sent = region.map(|_| frame.seq);
        self.on_sent(frame.seq, std::time::Instant::now());
        region.map_or(&frame.wire_bytes, |patch| patch.bytes.as_slice())
    }

    fn can_send(&self, now: std::time::Instant) -> bool {
        !self.enabled
            || self.pending.len() < self.max_in_flight
            || self.pending.front().is_some_and(|(_, sent_at)| {
                now.saturating_duration_since(*sent_at) >= SCREEN_ACK_STALL_TIMEOUT
            })
    }

    fn stall_deadline(&self) -> Option<tokio::time::Instant> {
        if !self.enabled || self.pending.len() < self.max_in_flight {
            return None;
        }
        self.pending
            .front()
            .map(|(_, sent_at)| tokio::time::Instant::from_std(*sent_at + SCREEN_ACK_STALL_TIMEOUT))
    }

    fn on_sent(&mut self, seq: u32, now: std::time::Instant) {
        if !self.enabled {
            return;
        }
        while self.pending.len() >= self.max_in_flight {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, now));
    }

    // A rejected patch requests a single self-contained retry. Failure of
    // that full frame cannot cause a resend loop.
    pub(super) fn on_ack(&mut self, seq: u32, decoded: Option<bool>) -> bool {
        let Some(pos) = self.pending.iter().position(|(s, _)| *s == seq) else {
            return false;
        };
        self.pending.drain(..=pos);
        self.applied = (decoded == Some(true)).then_some(seq);
        self.region_sent.take() == Some(seq) && decoded == Some(false)
    }
}

pub(super) async fn wait_for_next_screen_frame(
    rx_opt: &mut Option<watch::Receiver<Option<Arc<ScreenFrame>>>>,
    flow: &ScreenFlowControl,
) -> Option<Arc<ScreenFrame>> {
    let Some(rx) = rx_opt else {
        return std::future::pending().await;
    };
    if !flow.can_send(std::time::Instant::now()) {
        if let Some(deadline) = flow.stall_deadline() {
            tokio::time::sleep_until(deadline).await;
        }
    }
    if rx.changed().await.is_ok() {
        rx.borrow_and_update().clone()
    } else {
        std::future::pending().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seq: u32) -> ScreenFrame {
        let mut f = ScreenFrame::encode_new(seq, 0, 1, 2800, 1575, Default::default(), &[42; 800]);
        f.with_region(seq - 1, [100, 66, 20, 30], &[88; 128]);
        f
    }

    fn flow(desktop: DesktopStream) -> ScreenFlowControl {
        let mut flow = ScreenFlowControl::default();
        flow.configure(
            true,
            ScreenStreamConfig {
                desktop,
                ..Default::default()
            },
            false,
        );
        flow
    }

    #[test]
    fn worker_presets_allow_overlap_but_stop_at_the_negotiated_ack_limit() {
        let now = std::time::Instant::now();
        for (preset, desktop, limit) in [
            (ScreenQualityPreset::Native, DesktopStream::Regions, 2),
            (ScreenQualityPreset::Native, DesktopStream::Adaptive, 2),
            (ScreenQualityPreset::Hd, DesktopStream::LocalCursor, 3),
            (ScreenQualityPreset::Balanced, DesktopStream::LocalCursor, 3),
            (ScreenQualityPreset::Eco, DesktopStream::LocalCursor, 3),
        ] {
            let cfg = ScreenStreamConfig {
                preset,
                desktop,
                ..Default::default()
            };
            let mut f = ScreenFlowControl::default();
            f.configure(true, cfg, false);
            for seq in 1..=limit {
                assert!(f.can_send(now));
                f.on_sent(seq, now);
            }
            assert!(!f.can_send(now));
            f.on_ack(1, Some(true));
            assert!(f.can_send(now));
            f.on_sent(limit + 1, now);
            assert!(!f.can_send(now));
            f.configure(true, cfg, true);
            f.on_sent(10, now);
            assert!(!f.can_send(now));
        }
    }

    #[test]
    fn cached_detail_is_only_delivered_to_a_viewer_that_requested_it() {
        let args = [
            ("cursor", "local"),
            ("still", "png"),
            ("flow", "ack"),
            ("detail", "0,0,2500,2500"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let (cfg, _, _) = ScreenStreamConfig::from_subscribe_args(&args);
        let mut zoom = flow(cfg.desktop);
        let mut detail = sample(2);
        detail.wire_bytes[3] = 5;
        assert!(zoom.accepts(&detail));
        assert!(zoom.accepts(&sample(1)));
        zoom.next_bytes(&detail);
        zoom.configure(true, cfg, true);
        assert!(!zoom.can_send(std::time::Instant::now()));
        zoom.on_ack(detail.seq, Some(true));
        assert!(zoom.can_send(std::time::Instant::now()));
        assert!(!flow(DesktopStream::Regions).accepts(&detail));
        zoom.configure(true, ScreenStreamConfig::default(), false);
        assert!(!zoom.accepts(&detail));
    }

    #[test]
    fn patch_needs_opt_in_and_the_exact_confirmed_source() {
        let mut f = flow(DesktopStream::Regions);
        assert_eq!(f.next_bytes(&sample(1))[3], 0);
        assert_eq!(f.next_bytes(&sample(2))[3], 0);
        assert!(!f.on_ack(1, Some(true)));
        assert!(!f.on_ack(2, Some(true)));
        let third = sample(3);
        let sent = f.next_bytes(&third);
        assert_eq!(sent[3], 3);
        assert_eq!(&sent[12..24], &[0, 0, 0, 2, 0, 100, 0, 66, 0, 20, 0, 30]);
        assert!(!f.on_ack(3, Some(true)));
        assert_eq!(f.next_bytes(&sample(5))[3], 0); // skipped 4
        f.on_ack(5, None);
        assert_eq!(f.next_bytes(&sample(6))[3], 0);
        f.on_ack(6, Some(true));
        f.clear();
        assert_eq!(f.next_bytes(&sample(7))[3], 0);
        let mut edge = flow(DesktopStream::Text);
        edge.next_bytes(&sample(1));
        edge.on_ack(1, Some(true));
        assert_eq!(edge.next_bytes(&sample(2))[3], 0);
    }

    #[test]
    fn failed_composition_retries_the_latest_full_image_only_once() {
        let mut f = flow(DesktopStream::Regions);
        f.next_bytes(&sample(1));
        f.on_ack(1, Some(true));
        assert_eq!(f.next_bytes(&sample(2))[3], 3);
        assert!(!f.on_ack(99, Some(false)));
        assert!(f.on_ack(2, Some(false)));
        assert_eq!(f.next_bytes(&sample(2))[3], 0);
        assert!(!f.on_ack(2, Some(false)));
        assert!(!f.on_ack(2, Some(true)));
        assert_eq!(f.next_bytes(&sample(3))[3], 0);
    }
}
