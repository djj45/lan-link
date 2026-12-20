use super::{watch, Arc, ScreenFrame, ScreenQualityPreset, VecDeque};
use crate::screen_stream::{DesktopStream, ScreenStreamConfig};
use std::borrow::Cow;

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

    pub(super) fn next_bytes<'a>(&mut self, frame: &'a ScreenFrame) -> Cow<'a, [u8]> {
        // Only use an acknowledged base. A single replacement can cover
        // several skipped updates to the same spinner or caret.
        let region = frame
            .region
            .as_ref()
            .zip(self.applied)
            .filter(|(patch, seq)| self.regions && self.pending.is_empty() && patch.covers(*seq));
        self.region_sent = region.map(|_| frame.seq);
        self.on_sent(frame.seq, std::time::Instant::now());
        match region {
            Some((patch, seq)) if seq != patch.base => {
                let mut bytes = patch.bytes.clone();
                bytes[12..16].copy_from_slice(&seq.to_be_bytes());
                Cow::Owned(bytes)
            }
            Some((patch, _)) => Cow::Borrowed(&patch.bytes),
            None => Cow::Borrowed(&frame.wire_bytes),
        }
    }

    fn pending_base_deadline(&self, frame: &ScreenFrame) -> Option<tokio::time::Instant> {
        let (seq, sent_at) = self.pending.back()?;
        if !self.regions || !frame.region.as_ref()?.covers(*seq) {
            return None;
        }
        Some(tokio::time::Instant::from_std(
            *sent_at + SCREEN_ACK_STALL_TIMEOUT,
        ))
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
    if rx.changed().await.is_err() {
        return std::future::pending().await;
    }
    loop {
        let frame = rx.borrow_and_update().clone();
        let Some(deadline) = frame.as_deref().and_then(|f| flow.pending_base_deadline(f)) else {
            return frame;
        };
        // Sending another full image while its base is decoding can prevent
        // a fast animation from ever using patches. Leave this frame ready
        // if the socket's ACK branch cancels us. A new full image (including
        // a locked desktop) must still wake us without waiting for the ACK.
        let mut updates = rx.clone();
        rx.mark_changed();
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return rx.borrow_and_update().clone(),
            changed = updates.changed() => {
                if changed.is_err() { return rx.borrow_and_update().clone(); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seq: u32) -> ScreenFrame {
        let mut f = ScreenFrame::encode_new(seq, 0, 1, 2800, 1575, Default::default(), &[42; 800]);
        f.with_region(seq - 1, [100, 66, 20, 30], &[88; 128], None);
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

    fn changed(before: &ScreenFrame, rect: [u16; 4]) -> ScreenFrame {
        let mut f = ScreenFrame::encode_new(
            before.seq.wrapping_add(1),
            0,
            1,
            2800,
            1575,
            Default::default(),
            &[42; 800],
        );
        f.with_region(before.seq, rect, &[88; 128], Some(before));
        f
    }

    #[test]
    fn only_fully_covered_replacements_can_skip_a_confirmed_intermediate_image() {
        let mut f = flow(DesktopStream::Regions);
        let initial = sample(u32::MAX - 1);
        let first = changed(&initial, [100, 60, 20, 30]);
        let second = changed(&first, [98, 55, 32, 40]);
        let third = changed(&second, [98, 55, 32, 40]);
        f.next_bytes(&initial);
        f.on_ack(initial.seq, Some(true));
        let patch = f.next_bytes(&third);
        assert_eq!(patch[3], 3);
        assert_eq!(&patch[12..16], &initial.seq.to_be_bytes());
        // Rebasing is per viewer. Another socket still has the original header.
        assert_eq!(
            &third.region.as_ref().unwrap().bytes[12..16],
            &second.seq.to_be_bytes()
        );
        assert!(f.on_ack(third.seq, Some(false)));
        assert_eq!(f.next_bytes(&third)[3], 0);
        f.on_ack(third.seq, Some(true));
        let fourth = changed(&third, [98, 55, 32, 40]);
        for rect in [[99, 55, 32, 40], [98, 55, 32, 39], [250, 55, 32, 40]] {
            let partial = changed(&fourth, rect);
            assert!(!partial.region.as_ref().unwrap().covers(third.seq));
        }
        let separate = changed(&fourth, [195, 76, 18, 24]);
        assert_eq!(f.next_bytes(&separate)[3], 0);
    }

    #[tokio::test(start_paused = true)]
    async fn pending_reference_waits_for_its_ack_and_coalesces_spinner_updates() {
        let mut f = flow(DesktopStream::Regions);
        let first = sample(1);
        let second = changed(&first, [60, 20, 18, 18]);
        let third = changed(&second, [60, 20, 18, 18]);
        let (tx, receiver) = watch::channel(None);
        let mut rx = Some(receiver);
        f.next_bytes(&first);
        tx.send_replace(Some(Arc::new(second)));
        use tokio::time::{timeout, Duration};
        // Emulate cancellation by the websocket when the ACK arrives.
        assert!(timeout(
            Duration::from_millis(10),
            wait_for_next_screen_frame(&mut rx, &f)
        )
        .await
        .is_err());
        tx.send_replace(Some(Arc::new(third)));
        assert!(timeout(
            Duration::from_millis(10),
            wait_for_next_screen_frame(&mut rx, &f)
        )
        .await
        .is_err());
        f.on_ack(1, Some(true));
        let frame = wait_for_next_screen_frame(&mut rx, &f).await.unwrap();
        assert_eq!(frame.seq, 3);
        let bytes = f.next_bytes(&frame);
        assert_eq!(bytes[3], 3);
        assert_eq!(&bytes[12..16], &1u32.to_be_bytes());
        assert!(timeout(
            Duration::from_millis(10),
            wait_for_next_screen_frame(&mut rx, &f)
        )
        .await
        .is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_a_patch_cannot_block_a_new_desktop_or_get_stuck() {
        let mut f = flow(DesktopStream::Regions);
        let (tx, receiver) = watch::channel(None);
        let mut rx = Some(receiver);
        f.next_bytes(&sample(1));
        tx.send_replace(Some(Arc::new(sample(2))));
        let block = wait_for_next_screen_frame(&mut rx, &f);
        let lock = async {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            tx.send_replace(None);
        };
        let (frame, _) = tokio::join!(block, lock);
        assert!(frame.is_none());
        tx.send_replace(Some(Arc::new(sample(2))));
        let timed_out = wait_for_next_screen_frame(&mut rx, &f).await.unwrap();
        assert_eq!(f.next_bytes(&timed_out)[3], 0);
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
