//! DXGI Desktop Duplication capture, D3D11 3D supersampled downscaler, dirty-rect
//! motion classification, and O(1) hardware cursor patch compositing.
use std::{sync::OnceLock, time::Instant};

use windows::{
    core::{Interface, PCSTR},
    Win32::{
        Foundation::{HMODULE, RECT as WinRect},
        Graphics::{
            Direct3D::{
                Fxc::D3DCompile, ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
                D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
            },
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader,
                ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11Resource, ID3D11SamplerState,
                ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
                D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_COMPARISON_NEVER,
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE,
                D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE,
                D3D11_MAP_READ, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
                D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT,
                D3D11_USAGE_STAGING, D3D11_VIEWPORT,
            },
            Dxgi::{
                Common::{
                    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY,
                    DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
                },
                CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
                IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
                DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
                DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
                DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
            },
        },
    },
};
use windows_sys::Win32::Foundation::RECT as SysRect;

const MINOR_MOTION_MAX_AREA_PCT: u64 = 6;

const DOWNSCALE_HLSL: &str = include_str!("desktop_scale.hlsl");

/// Fast CPU bilinear downscaler used only when D3D11 3D shader scaling is
/// unavailable on the active GPU/driver.
fn downscale_bgra_bilinear(
    src: &[u8],
    src_pitch: usize,
    src_size: (u32, u32),
    dst: &mut [u8],
    dst_size: (u16, u16),
) {
    let (sw, sh) = (src_size.0 as usize, src_size.1 as usize);
    let (dw, dh) = (usize::from(dst_size.0), usize::from(dst_size.1));
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src_pitch < sw * 4 {
        return;
    }
    for dy in 0..dh {
        let sy_num = ((dy as i64 * 2 + 1) * (sh as i64) * 32768) / (dh as i64) - 32768;
        let sy_fp = sy_num.max(0) as u64;
        let sy0 = ((sy_fp >> 16) as usize).min(sh - 1);
        let sy1 = (sy0 + 1).min(sh - 1);
        let fy = ((sy_fp & 0xffff) >> 8) as u32;
        let iy = 256 - fy;

        let row0 = &src[sy0 * src_pitch..sy0 * src_pitch + sw * 4];
        let row1 = &src[sy1 * src_pitch..sy1 * src_pitch + sw * 4];
        let dst_row = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];

        for dx in 0..dw {
            let sx_num = ((dx as i64 * 2 + 1) * (sw as i64) * 32768) / (dw as i64) - 32768;
            let sx_fp = sx_num.max(0) as u64;
            let sx0 = ((sx_fp >> 16) as usize).min(sw - 1);
            let sx1 = (sx0 + 1).min(sw - 1);
            let fx = ((sx_fp & 0xffff) >> 8) as u32;
            let ix = 256 - fx;

            let w00 = ix * iy;
            let w10 = fx * iy;
            let w01 = ix * fy;
            let w11 = fx * fy;

            let i0 = sx0 * 4;
            let i1 = sx1 * 4;
            let di = dx * 4;

            for c in 0..3 {
                let v = u32::from(row0[i0 + c]) * w00
                    + u32::from(row0[i1 + c]) * w10
                    + u32::from(row1[i0 + c]) * w01
                    + u32::from(row1[i1 + c]) * w11;
                dst_row[di + c] = ((v + 32768) >> 16) as u8;
            }
            dst_row[di + 3] = 255;
        }
    }
}

/// Saves the small rectangle behind the hardware cursor so mouse-only updates
/// can restore the clean desktop in O(1) without touching the rest of the frame.
#[derive(Default)]
struct SavedPatch {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pixels: Vec<u8>,
}

impl SavedPatch {
    fn clear(&mut self) {
        self.w = 0;
        self.h = 0;
    }

    fn save(&mut self, frame: &[u8], frame_w: usize, x: usize, y: usize, w: usize, h: usize) {
        self.x = x;
        self.y = y;
        self.w = w;
        self.h = h;
        let row_bytes = w * 4;
        self.pixels.resize(row_bytes * h, 0);
        for row in 0..h {
            let src_off = ((y + row) * frame_w + x) * 4;
            let dst_off = row * row_bytes;
            self.pixels[dst_off..dst_off + row_bytes]
                .copy_from_slice(&frame[src_off..src_off + row_bytes]);
        }
    }

    fn restore(&mut self, frame: &mut [u8], frame_w: usize) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let row_bytes = self.w * 4;
        for row in 0..self.h {
            let src_off = row * row_bytes;
            let dst_off = ((self.y + row) * frame_w + self.x) * 4;
            frame[dst_off..dst_off + row_bytes]
                .copy_from_slice(&self.pixels[src_off..src_off + row_bytes]);
        }
        self.w = 0;
        self.h = 0;
    }
}

#[derive(Default)]
struct CursorState {
    visible: bool,
    pos: (i32, i32),
    shape_type: u32,
    width: u32,
    height: u32,
    pitch: u32,
    data: Vec<u8>,
}

impl CursorState {
    fn draw_onto(
        &self,
        frame: &mut [u8],
        frame_size: (u16, u16),
        src_size: (u32, u32),
        patch: Option<&mut SavedPatch>,
    ) {
        if !self.visible
            || self.data.is_empty()
            || self.width == 0
            || self.height == 0
            || self.pitch == 0
            || src_size.0 == 0
            || src_size.1 == 0
        {
            return;
        }
        let mono_type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32;
        let color_type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32;
        let masked_type = DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32;

        let src_cursor_h = if self.shape_type == mono_type {
            self.height / 2
        } else {
            self.height
        };
        if src_cursor_h == 0 {
            return;
        }

        let (fw, fh) = (i32::from(frame_size.0), i32::from(frame_size.1));
        let sx = f64::from(fw) / f64::from(src_size.0);
        let sy = f64::from(fh) / f64::from(src_size.1);
        let dx0 = (f64::from(self.pos.0) * sx).round() as i32;
        let dy0 = (f64::from(self.pos.1) * sy).round() as i32;
        let dw = (f64::from(self.width) * sx).round().max(1.) as i32;
        let dh = (f64::from(src_cursor_h) * sy).round().max(1.) as i32;

        let clip_x0 = dx0.max(0);
        let clip_y0 = dy0.max(0);
        let clip_x1 = (dx0 + dw).min(fw);
        let clip_y1 = (dy0 + dh).min(fh);
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return;
        }

        let frame_w = fw as usize;
        if let Some(patch) = patch {
            patch.save(
                frame,
                frame_w,
                clip_x0 as usize,
                clip_y0 as usize,
                (clip_x1 - clip_x0) as usize,
                (clip_y1 - clip_y0) as usize,
            );
        }

        let pitch = self.pitch as usize;
        for py in clip_y0..clip_y1 {
            let cy = (((py - dy0) as u64 * u64::from(src_cursor_h)) / dh as u64)
                .min(u64::from(src_cursor_h - 1)) as usize;
            for px in clip_x0..clip_x1 {
                let cx = (((px - dx0) as u64 * u64::from(self.width)) / dw as u64)
                    .min(u64::from(self.width - 1)) as usize;
                let dst_idx = (py as usize * frame_w + px as usize) * 4;

                if self.shape_type == mono_type {
                    let and_off = cy * pitch + (cx >> 3);
                    let xor_off = (cy + src_cursor_h as usize) * pitch + (cx >> 3);
                    if xor_off >= self.data.len() {
                        continue;
                    }
                    let bit = 0x80u8 >> (cx & 7);
                    let and_bit = (self.data[and_off] & bit) != 0;
                    let xor_bit = (self.data[xor_off] & bit) != 0;
                    match (and_bit, xor_bit) {
                        (false, false) => {
                            frame[dst_idx] = 0;
                            frame[dst_idx + 1] = 0;
                            frame[dst_idx + 2] = 0;
                        }
                        (false, true) => {
                            frame[dst_idx] = 255;
                            frame[dst_idx + 1] = 255;
                            frame[dst_idx + 2] = 255;
                        }
                        (true, true) => {
                            frame[dst_idx] ^= 0xff;
                            frame[dst_idx + 1] ^= 0xff;
                            frame[dst_idx + 2] ^= 0xff;
                        }
                        (true, false) => {}
                    }
                } else if self.shape_type == color_type {
                    let src_idx = cy * pitch + cx * 4;
                    if src_idx + 3 >= self.data.len() {
                        continue;
                    }
                    let sa = u32::from(self.data[src_idx + 3]);
                    if sa == 255 {
                        frame[dst_idx..dst_idx + 3]
                            .copy_from_slice(&self.data[src_idx..src_idx + 3]);
                    } else if sa > 0 {
                        let inv = 255 - sa;
                        for c in 0..3 {
                            let s = u32::from(self.data[src_idx + c]);
                            let d = u32::from(frame[dst_idx + c]);
                            frame[dst_idx + c] = ((s * sa + d * inv + 127) / 255) as u8;
                        }
                    }
                } else if self.shape_type == masked_type {
                    let src_idx = cy * pitch + cx * 4;
                    if src_idx + 3 >= self.data.len() {
                        continue;
                    }
                    let mask = self.data[src_idx + 3];
                    if mask == 0 {
                        frame[dst_idx..dst_idx + 3]
                            .copy_from_slice(&self.data[src_idx..src_idx + 3]);
                    } else {
                        frame[dst_idx] ^= self.data[src_idx];
                        frame[dst_idx + 1] ^= self.data[src_idx + 1];
                        frame[dst_idx + 2] ^= self.data[src_idx + 2];
                    }
                }
            }
        }
    }
}

struct AcquiredFrame<'a>(&'a IDXGIOutputDuplication);

impl Drop for AcquiredFrame<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

struct MappedTexture<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);

impl Drop for MappedTexture<'_> {
    fn drop(&mut self) {
        unsafe {
            self.0.Unmap(self.1, 0);
        }
    }
}

fn compile_hlsl(entry: &[u8], target: &[u8]) -> windows::core::Result<ID3DBlob> {
    let mut blob = None;
    unsafe {
        D3DCompile(
            DOWNSCALE_HLSL.as_ptr().cast(),
            DOWNSCALE_HLSL.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr()),
            PCSTR(target.as_ptr()),
            0,
            0,
            &mut blob,
            None,
        )?;
    }
    blob.ok_or(windows::core::Error::empty())
}

// Viewport changes need new render targets, not another HLSL compilation.
// Cache only immutable bytecode. Each capture owns its own device objects.
fn shader_bytecode(
    cache: &'static OnceLock<Vec<u8>>,
    entry: &[u8],
    target: &[u8],
) -> windows::core::Result<&'static [u8]> {
    if let Some(bytes) = cache.get() {
        return Ok(bytes);
    }
    let blob = compile_hlsl(entry, target)?;
    // The compiler owns this memory until the blob is released below.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    Ok(cache.get_or_init(|| bytes.to_vec()))
}

/// Downscales desktop frames directly on the D3D11 3D engine (no cross-engine
/// VideoProcessor queue sync) using a Catmull-Rom + CAS pixel shader.
struct ShaderScaler {
    dst_tex: ID3D11Texture2D,
    dst_rtv: ID3D11RenderTargetView,
    viewport: D3D11_VIEWPORT,
    staging_tex: ID3D11Texture2D,
    _vs: ID3D11VertexShader,
    _ps: ID3D11PixelShader,
    _sampler: ID3D11SamplerState,
    _rasterizer: ID3D11RasterizerState,
}

impl ShaderScaler {
    fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_srv: &ID3D11ShaderResourceView,
        dst_size: (u16, u16),
    ) -> windows::core::Result<Self> {
        static VS: OnceLock<Vec<u8>> = OnceLock::new();
        static PS: OnceLock<Vec<u8>> = OnceLock::new();
        let vs_bytes = shader_bytecode(&VS, b"vs_main\0", b"vs_4_0\0")?;
        let ps_bytes = shader_bytecode(&PS, b"ps_main\0", b"ps_4_0\0")?;

        let mut vs = None;
        let mut ps = None;
        unsafe {
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs))?;
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps))?;
        }
        let vs = vs.ok_or(windows::core::Error::empty())?;
        let ps = ps.ok_or(windows::core::Error::empty())?;

        let dst_tex = create_texture_2d(
            device,
            u32::from(dst_size.0),
            u32::from(dst_size.1),
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET.0 as u32,
            0,
        )?;
        let staging_tex = create_texture_2d(
            device,
            u32::from(dst_size.0),
            u32::from(dst_size.1),
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;

        let mut dst_rtv = None;
        unsafe {
            device.CreateRenderTargetView(
                &dst_tex.cast::<ID3D11Resource>()?,
                None,
                Some(&mut dst_rtv),
            )?;
        }
        let dst_rtv = dst_rtv.ok_or(windows::core::Error::empty())?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe {
            device.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
        }
        let sampler = sampler.ok_or(windows::core::Error::empty())?;

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: false.into(),
            ..Default::default()
        };
        let mut rasterizer = None;
        unsafe {
            device.CreateRasterizerState(&rast_desc, Some(&mut rasterizer))?;
        }
        let rasterizer = rasterizer.ok_or(windows::core::Error::empty())?;

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: f32::from(dst_size.0),
            Height: f32::from(dst_size.1),
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // Both sizes share the same source, shaders and sampler. Bind the
        // output and viewport at draw time so we can switch without recompiling.
        unsafe {
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.IASetInputLayout(None);
            context.VSSetShader(&vs, None);
            context.PSSetShader(&ps, None);
            context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(src_srv.clone())]));
            context.RSSetState(&rasterizer);
        }

        Ok(Self {
            dst_tex,
            dst_rtv,
            viewport,
            staging_tex,
            _vs: vs,
            _ps: ps,
            _sampler: sampler,
            _rasterizer: rasterizer,
        })
    }

    fn scale_to_staging(&self, context: &ID3D11DeviceContext) -> &ID3D11Texture2D {
        unsafe {
            context.RSSetViewports(Some(&[self.viewport]));
            context.OMSetRenderTargets(Some(&[Some(self.dst_rtv.clone())]), None);
            context.Draw(3, 0);
            context.CopyResource(&self.staging_tex, &self.dst_tex);
        }
        &self.staging_tex
    }
}

fn create_texture_2d(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind_flags: u32,
    cpu_access_flags: u32,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind_flags,
        CPUAccessFlags: cpu_access_flags,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    }
    tex.ok_or(windows::core::Error::empty())
}

fn find_dxgi_output(r: SysRect) -> windows::core::Result<(IDXGIAdapter1, IDXGIOutput)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut adapter_idx = 0u32;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e),
        };
        adapter_idx += 1;
        let mut output_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(output_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            output_idx += 1;
            let desc = unsafe { output.GetDesc()? };
            if desc.AttachedToDesktop.as_bool()
                && desc.DesktopCoordinates.left == r.left
                && desc.DesktopCoordinates.top == r.top
                && desc.DesktopCoordinates.right == r.right
                && desc.DesktopCoordinates.bottom == r.bottom
            {
                return Ok((adapter, output));
            }
        }
    }
    Err(windows::core::Error::from(DXGI_ERROR_NOT_FOUND))
}

enum DxgiTransfer {
    Direct { staging: ID3D11Texture2D },
    ShaderScale(Box<ShaderScaler>),
    CpuScale { staging: ID3D11Texture2D },
}

pub(super) enum DxgiStep {
    Updated {
        acquired_at: Instant,
        major_motion: bool,
    },
    Timeout,
    NoChange,
    NeedsInitialSnapshot,
}

#[derive(Debug)]
pub(super) enum DxgiError {
    AccessLost,
    Unsupported,
}

fn is_major_desktop_motion(
    duplication: &IDXGIOutputDuplication,
    info: &DXGI_OUTDUPL_FRAME_INFO,
    src_size: (u32, u32),
    dirty_rects: &mut Vec<WinRect>,
    move_rects: &mut Vec<DXGI_OUTDUPL_MOVE_RECT>,
) -> bool {
    let total_pixels = u64::from(src_size.0) * u64::from(src_size.1);
    if total_pixels == 0 || info.TotalMetadataBufferSize == 0 {
        return true;
    }
    let meta_bytes = info.TotalMetadataBufferSize as usize;

    let max_moves = (meta_bytes / size_of::<DXGI_OUTDUPL_MOVE_RECT>()).max(1);
    if move_rects.len() < max_moves {
        move_rects.resize(max_moves, DXGI_OUTDUPL_MOVE_RECT::default());
    }
    let mut move_bytes_req = 0u32;
    let move_ok = unsafe {
        duplication.GetFrameMoveRects(
            (move_rects.len() * size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
            move_rects.as_mut_ptr(),
            &mut move_bytes_req,
        )
    }
    .is_ok();
    if !move_ok {
        return true;
    }
    let move_count = (move_bytes_req as usize) / size_of::<DXGI_OUTDUPL_MOVE_RECT>();

    let max_dirty = (meta_bytes / size_of::<WinRect>()).max(1);
    if dirty_rects.len() < max_dirty {
        dirty_rects.resize(max_dirty, WinRect::default());
    }
    let mut dirty_bytes_req = 0u32;
    let dirty_ok = unsafe {
        duplication.GetFrameDirtyRects(
            (dirty_rects.len() * size_of::<WinRect>()) as u32,
            dirty_rects.as_mut_ptr(),
            &mut dirty_bytes_req,
        )
    }
    .is_ok();
    if !dirty_ok {
        return true;
    }
    let dirty_count = (dirty_bytes_req as usize) / size_of::<WinRect>();

    let mut changed_pixels = 0u64;
    for mv in &move_rects[..move_count.min(move_rects.len())] {
        let r = mv.DestinationRect;
        let w = (r.right - r.left).max(0) as u64;
        let h = (r.bottom - r.top).max(0) as u64;
        changed_pixels = changed_pixels.saturating_add(w * h);
    }
    for r in &dirty_rects[..dirty_count.min(dirty_rects.len())] {
        let w = (r.right - r.left).max(0) as u64;
        let h = (r.bottom - r.top).max(0) as u64;
        changed_pixels = changed_pixels.saturating_add(w * h);
    }

    changed_pixels.saturating_mul(100) > total_pixels.saturating_mul(MINOR_MOTION_MAX_AREA_PCT)
}

struct StillTransfer {
    size: (u16, u16),
    transfer: DxgiTransfer,
    pixels: Vec<u8>,
}

pub(super) struct DxgiCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    desktop_cache: ID3D11Texture2D,
    desktop_srv: ID3D11ShaderResourceView,
    transfer: DxgiTransfer,
    still: Option<StillTransfer>,
    draw_cursor: bool,
    src_size: (u32, u32),
    dst_size: (u16, u16),
    frame_bgra: Vec<u8>,
    has_desktop: bool,
    cursor: CursorState,
    saved_patch: SavedPatch,
    dirty_rects: Vec<WinRect>,
    move_rects: Vec<DXGI_OUTDUPL_MOVE_RECT>,
}

fn build_dxgi_transfer(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    desktop_srv: &ID3D11ShaderResourceView,
    src_size: (u32, u32),
    dst_size: (u16, u16),
) -> Result<DxgiTransfer, DxgiError> {
    if u32::from(dst_size.0) == src_size.0 && u32::from(dst_size.1) == src_size.1 {
        let staging = create_texture_2d(
            device,
            src_size.0,
            src_size.1,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )
        .map_err(|_| DxgiError::Unsupported)?;
        Ok(DxgiTransfer::Direct { staging })
    } else if let Ok(scaler) = ShaderScaler::new(device, context, desktop_srv, dst_size) {
        Ok(DxgiTransfer::ShaderScale(Box::new(scaler)))
    } else {
        let staging = create_texture_2d(
            device,
            src_size.0,
            src_size.1,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )
        .map_err(|_| DxgiError::Unsupported)?;
        Ok(DxgiTransfer::CpuScale { staging })
    }
}

impl DxgiCapture {
    pub(super) fn new(
        r: SysRect,
        dst_size: (u16, u16),
        draw_cursor: bool,
    ) -> Result<Self, DxgiError> {
        let src_w = (r.right - r.left) as u32;
        let src_h = (r.bottom - r.top) as u32;
        if src_w == 0 || src_h == 0 {
            return Err(DxgiError::Unsupported);
        }

        let (adapter, output) = find_dxgi_output(r).map_err(|_| DxgiError::Unsupported)?;
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device = None;
        let mut context = None;
        unsafe {
            let adapter_base: IDXGIAdapter = adapter.cast().map_err(|_| DxgiError::Unsupported)?;
            D3D11CreateDevice(
                &adapter_base,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|_| DxgiError::Unsupported)?;
        }
        let device = device.ok_or(DxgiError::Unsupported)?;
        let context = context.ok_or(DxgiError::Unsupported)?;

        // Prefer DuplicateOutput1 so Windows 11 HDR desktops are tone-mapped to
        // SDR BGRA8 on the GPU by DWM instead of returning 16-bit float pixels.
        let duplication = if let Ok(output5) = output.cast::<IDXGIOutput5>() {
            unsafe { output5.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) }.or_else(
                |_| {
                    let output1: IDXGIOutput1 = output.cast()?;
                    unsafe { output1.DuplicateOutput(&device) }
                },
            )
        } else {
            let output1: IDXGIOutput1 = output.cast().map_err(|_| DxgiError::Unsupported)?;
            unsafe { output1.DuplicateOutput(&device) }
        }
        .map_err(|e| {
            if e.code() == DXGI_ERROR_ACCESS_LOST {
                DxgiError::AccessLost
            } else {
                DxgiError::Unsupported
            }
        })?;

        let dupl_desc = unsafe { duplication.GetDesc() };
        if dupl_desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
            && dupl_desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
        {
            return Err(DxgiError::Unsupported);
        }

        let desktop_cache = create_texture_2d(
            &device,
            src_w,
            src_h,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
            0,
        )
        .map_err(|_| DxgiError::Unsupported)?;
        let mut desktop_srv = None;
        unsafe {
            device
                .CreateShaderResourceView(
                    &desktop_cache
                        .cast::<ID3D11Resource>()
                        .map_err(|_| DxgiError::Unsupported)?,
                    None,
                    Some(&mut desktop_srv),
                )
                .map_err(|_| DxgiError::Unsupported)?;
        }
        let desktop_srv = desktop_srv.ok_or(DxgiError::Unsupported)?;

        let transfer =
            build_dxgi_transfer(&device, &context, &desktop_srv, (src_w, src_h), dst_size)?;

        let buf_len = usize::from(dst_size.0) * usize::from(dst_size.1) * 4;
        Ok(Self {
            device,
            context,
            duplication,
            desktop_cache,
            desktop_srv,
            transfer,
            draw_cursor,
            still: None,
            src_size: (src_w, src_h),
            dst_size,
            frame_bgra: vec![0u8; buf_len],
            has_desktop: false,
            cursor: CursorState::default(),
            saved_patch: SavedPatch::default(),
            dirty_rects: Vec::new(),
            move_rects: Vec::new(),
        })
    }

    pub(super) fn retarget_size(&mut self, dst_size: (u16, u16)) -> Result<bool, DxgiError> {
        if self.dst_size == dst_size {
            return Ok(self.has_desktop);
        }
        self.transfer = build_dxgi_transfer(
            &self.device,
            &self.context,
            &self.desktop_srv,
            self.src_size,
            dst_size,
        )?;
        self.still = None;
        self.dst_size = dst_size;
        self.saved_patch.clear();
        let buf_len = usize::from(dst_size.0) * usize::from(dst_size.1) * 4;
        self.frame_bgra.resize(buf_len, 0);
        if self.has_desktop {
            copy_desktop_texture(
                &self.context,
                &self.transfer,
                self.src_size,
                self.dst_size,
                &mut self.frame_bgra,
                &self.desktop_cache,
            )?;
            if self.draw_cursor {
                self.cursor.draw_onto(
                    &mut self.frame_bgra,
                    self.dst_size,
                    self.src_size,
                    Some(&mut self.saved_patch),
                );
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) fn has_desktop(&self) -> bool {
        self.has_desktop
    }

    pub(super) fn pixels(&self) -> &[u8] {
        &self.frame_bgra
    }

    // The cache is the original desktop texture, never a JPEG or the
    // motion-size readback. Use the full source for the settled text frame.
    pub(super) fn still_pixels(&mut self, size: (u16, u16)) -> Result<&[u8], DxgiError> {
        if size == self.dst_size {
            return Ok(self.pixels());
        }
        if self.still.as_ref().is_none_or(|t| t.size != size) {
            let transfer = build_dxgi_transfer(
                &self.device,
                &self.context,
                &self.desktop_srv,
                self.src_size,
                size,
            )?;
            self.still = Some(StillTransfer {
                size,
                transfer,
                pixels: vec![0; usize::from(size.0) * usize::from(size.1) * 4],
            });
        }
        let still = self.still.as_mut().ok_or(DxgiError::Unsupported)?;
        copy_desktop_texture(
            &self.context,
            &still.transfer,
            self.src_size,
            size,
            &mut still.pixels,
            &self.desktop_cache,
        )?;
        // The adaptive still has its own size and fresh readback. Leave the
        // motion buffer's cursor restore patch intact for mouse-only updates.
        if self.draw_cursor {
            self.cursor
                .draw_onto(&mut still.pixels, size, self.src_size, None);
        }
        Ok(&still.pixels)
    }

    pub(super) fn acquire_next(&mut self, timeout_ms: u32) -> Result<DxgiStep, DxgiError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let acquire_res = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        };
        if let Err(err) = acquire_res {
            return match err.code() {
                DXGI_ERROR_WAIT_TIMEOUT => Ok(DxgiStep::Timeout),
                DXGI_ERROR_ACCESS_LOST => Err(DxgiError::AccessLost),
                _ => Err(DxgiError::Unsupported),
            };
        }
        let acquired_at = Instant::now();
        let _release_guard = AcquiredFrame(&self.duplication);

        let mut mouse_changed = false;
        if self.draw_cursor && info.LastMouseUpdateTime != 0 {
            let new_visible = info.PointerPosition.Visible.as_bool();
            let new_pos = (
                info.PointerPosition.Position.x,
                info.PointerPosition.Position.y,
            );
            let mut shape_updated = false;
            if info.PointerShapeBufferSize > 0 {
                let need = info.PointerShapeBufferSize as usize;
                self.cursor.data.resize(need, 0);
                let mut required = 0u32;
                let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                let shape_ok = unsafe {
                    self.duplication.GetFramePointerShape(
                        info.PointerShapeBufferSize,
                        self.cursor.data.as_mut_ptr().cast(),
                        &mut required,
                        &mut shape_info,
                    )
                }
                .is_ok();
                if shape_ok {
                    self.cursor.data.truncate(required as usize);
                    self.cursor.shape_type = shape_info.Type;
                    self.cursor.width = shape_info.Width;
                    self.cursor.height = shape_info.Height;
                    self.cursor.pitch = shape_info.Pitch;
                    shape_updated = true;
                }
            }
            if self.cursor.visible != new_visible
                || (new_visible && (self.cursor.pos != new_pos || shape_updated))
            {
                mouse_changed = true;
            }
            self.cursor.visible = new_visible;
            self.cursor.pos = new_pos;
        }

        let desktop_changed = info.LastPresentTime != 0;
        if desktop_changed {
            let desktop_tex: ID3D11Texture2D = resource
                .ok_or(DxgiError::Unsupported)?
                .cast()
                .map_err(|_| DxgiError::Unsupported)?;
            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                desktop_tex.GetDesc(&mut tex_desc);
            }
            if tex_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                || tex_desc.Width != self.src_size.0
                || tex_desc.Height != self.src_size.1
            {
                return Err(DxgiError::Unsupported);
            }

            let major_motion = self.has_desktop
                && is_major_desktop_motion(
                    &self.duplication,
                    &info,
                    self.src_size,
                    &mut self.dirty_rects,
                    &mut self.move_rects,
                );
            self.saved_patch.clear();
            unsafe {
                self.context.CopyResource(&self.desktop_cache, &desktop_tex);
            }
            copy_desktop_texture(
                &self.context,
                &self.transfer,
                self.src_size,
                self.dst_size,
                &mut self.frame_bgra,
                &self.desktop_cache,
            )?;
            self.has_desktop = true;
            if self.draw_cursor {
                self.cursor.draw_onto(
                    &mut self.frame_bgra,
                    self.dst_size,
                    self.src_size,
                    Some(&mut self.saved_patch),
                );
            }
            return Ok(DxgiStep::Updated {
                acquired_at,
                major_motion,
            });
        }

        if mouse_changed {
            if !self.has_desktop {
                return Ok(DxgiStep::NeedsInitialSnapshot);
            }
            self.saved_patch
                .restore(&mut self.frame_bgra, usize::from(self.dst_size.0));
            if self.draw_cursor {
                self.cursor.draw_onto(
                    &mut self.frame_bgra,
                    self.dst_size,
                    self.src_size,
                    Some(&mut self.saved_patch),
                );
            }
            return Ok(DxgiStep::Updated {
                acquired_at,
                major_motion: false,
            });
        }

        Ok(DxgiStep::NoChange)
    }
}

fn copy_desktop_texture(
    context: &ID3D11DeviceContext,
    transfer: &DxgiTransfer,
    src_size: (u32, u32),
    dst_size: (u16, u16),
    frame_bgra: &mut [u8],
    desktop_tex: &ID3D11Texture2D,
) -> Result<(), DxgiError> {
    let (dst_w, dst_h) = (usize::from(dst_size.0), usize::from(dst_size.1));
    match transfer {
        DxgiTransfer::Direct { staging } => {
            unsafe {
                context.CopyResource(staging, desktop_tex);
            }
            copy_mapped_rows(context, staging, dst_w, dst_h, frame_bgra)
        }
        DxgiTransfer::ShaderScale(scaler) => {
            let staging = scaler.scale_to_staging(context);
            copy_mapped_rows(context, staging, dst_w, dst_h, frame_bgra)
        }
        DxgiTransfer::CpuScale { staging } => {
            unsafe {
                context.CopyResource(staging, desktop_tex);
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context
                    .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|_| DxgiError::Unsupported)?;
            }
            let _unmap = MappedTexture(context, staging);
            let pitch = mapped.RowPitch as usize;
            let total = pitch * src_size.1 as usize;
            let src = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            downscale_bgra_bilinear(src, pitch, src_size, frame_bgra, dst_size);
            Ok(())
        }
    }
}

fn copy_mapped_rows(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    width: usize,
    height: usize,
    dst: &mut [u8],
) -> Result<(), DxgiError> {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe {
        context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|_| DxgiError::Unsupported)?;
    }
    let _unmap = MappedTexture(context, staging);
    let pitch = mapped.RowPitch as usize;
    let row_bytes = width * 4;
    if pitch < row_bytes || mapped.pData.is_null() {
        return Err(DxgiError::Unsupported);
    }
    let src_ptr = mapped.pData.cast::<u8>();
    if pitch == row_bytes {
        unsafe {
            std::ptr::copy_nonoverlapping(src_ptr, dst.as_mut_ptr(), row_bytes * height);
        }
    } else {
        for y in 0..height {
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src_ptr.add(y * pitch),
                    dst.as_mut_ptr().add(y * row_bytes),
                    row_bytes,
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_overlay_blends_and_restores_background_patch() {
        let mut frame = vec![100u8; 8 * 8 * 4];
        let original = frame.clone();
        let cursor = CursorState {
            visible: true,
            pos: (2, 2),
            shape_type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32,
            width: 2,
            height: 2,
            pitch: 8,
            data: vec![
                200, 50, 10, 255, // opaque pixel
                200, 50, 10, 0, // transparent pixel
                0, 0, 0, 128, // semi-transparent shadow
                255, 255, 255, 255,
            ],
        };
        let mut patch = SavedPatch::default();
        cursor.draw_onto(&mut frame, (8, 8), (8, 8), Some(&mut patch));
        let p0 = (2 * 8 + 2) * 4;
        assert_eq!(&frame[p0..p0 + 3], &[200, 50, 10]);
        let p1 = (2 * 8 + 3) * 4;
        assert_eq!(&frame[p1..p1 + 3], &[100, 100, 100]);

        let mut still = vec![100u8; 16 * 16 * 4];
        cursor.draw_onto(&mut still, (16, 16), (8, 8), None);
        let start = (4 * 16 + 4) * 4;
        assert_eq!(&still[start..start + 3], &[200, 50, 10]);
        patch.restore(&mut frame, 8);
        assert_eq!(frame, original);
    }

    #[test]
    fn bilinear_downscale_averages_exact_2x_blocks() {
        let src = [10u8, 80, 200, 255].repeat(4 * 4);
        let mut dst = vec![0u8; 2 * 2 * 4];
        downscale_bgra_bilinear(&src, 4 * 4, (4, 4), &mut dst, (2, 2));
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px, &[10, 80, 200, 255]);
        }
    }

    fn test_texture(
        src_pixels: &[u8],
        (sw, sh): (u32, u32),
    ) -> Option<(ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView)> {
        assert_eq!(src_pixels.len(), (sw * sh * 4) as usize);
        use windows::Win32::Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP, Direct3D11::D3D11_SUBRESOURCE_DATA,
        };

        let feature_levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
        let mut device = None;
        let mut context = None;
        let created = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if created.is_err() {
            return None;
        }
        let device = device.unwrap();
        let context = context.unwrap();

        let desc = D3D11_TEXTURE2D_DESC {
            Width: sw,
            Height: sh,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: src_pixels.as_ptr().cast(),
            SysMemPitch: sw * 4,
            SysMemSlicePitch: 0,
        };
        let mut src_tex = None;
        unsafe {
            device
                .CreateTexture2D(&desc, Some(&init), Some(&mut src_tex))
                .expect("create src texture");
        }
        let src_tex = src_tex.unwrap();
        let mut src_srv = None;
        unsafe {
            device
                .CreateShaderResourceView(
                    &src_tex.cast::<ID3D11Resource>().unwrap(),
                    None,
                    Some(&mut src_srv),
                )
                .expect("create src srv");
        }
        let src_srv = src_srv.unwrap();

        Some((device, context, src_srv))
    }

    #[test]
    fn scaled_text_keeps_the_ink_and_line_colours_without_red_cyan_fringes() {
        // Horizontal subpixel coverage on blue and neutral strokes, with a
        // solid coloured rule as a control. Match 3840 -> 2880 scaling.
        let mut pixels = Vec::new();
        for [bg, left, ink, right] in [
            [0xf6f7ebu32, 0xd8a094, 0x022c80, 0x68b7d3],
            [0xffffff, 0xdd8333, 0x232323, 0x3880ca],
            [0xffffff, 0xffffff, 0x0075e5, 0xffffff],
        ] {
            for _ in 0..16 {
                for x in 0..48 {
                    let rgb = match x % 12 {
                        5 => left,
                        6 | 7 => ink,
                        8 => right,
                        _ => bg,
                    };
                    pixels.extend_from_slice(&(rgb | 0xff000000).to_le_bytes());
                }
            }
        }
        let Some((device, context, srv)) = test_texture(&pixels, (48, 48)) else {
            return;
        };
        let scaler = ShaderScaler::new(&device, &context, &srv, (36, 36)).unwrap();
        let mut output = vec![0; 36 * 36 * 4];
        copy_mapped_rows(
            &context,
            scaler.scale_to_staging(&context),
            36,
            36,
            &mut output,
        )
        .unwrap();
        let rgb = |x: usize, y: usize| {
            let at = (y * 36 + x) * 4;
            [output[at + 2], output[at + 1], output[at]]
        };
        assert_eq!(rgb(5, 6), [2, 44, 128]);
        assert_eq!(rgb(1, 6), [246, 247, 235]);
        assert_eq!(rgb(5, 18), [35, 35, 35]);
        assert_eq!(rgb(5, 30), [0, 117, 229]);
        for x in [4, 6] {
            let [r, g, b] = rgb(x, 6);
            // Both edge colours should follow the blue-to-paper gradient.
            let t = f32::from(g.saturating_sub(44)) / 203.0;
            assert!((f32::from(r) - (2.0 + 244.0 * t)).abs() < 12.0);
            assert!((f32::from(b) - (128.0 + 107.0 * t)).abs() < 12.0);
            let neutral = rgb(x, 18);
            assert!(neutral.iter().max().unwrap() - neutral.iter().min().unwrap() <= 8);
        }
    }

    #[test]
    fn windowed_retina_preserves_thin_strokes_across_the_two_to_one_boundary() {
        let mut pixels = Vec::new();
        for y in 0..80 {
            for x in 0..1200 {
                let gray = if x < 400 {
                    ((x + y) % 2) as u8 * 255
                } else if x < 800 {
                    (x % 2) as u8 * 255
                } else if x % 12 == 0 {
                    32
                } else {
                    255
                };
                pixels.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
        let Some((device, context, srv)) = test_texture(&pixels, (1200, 80)) else {
            return;
        };
        for (w, h) in [(600u16, 40u16), (603, 40), (614, 41), (616, 41)] {
            let scaler = ShaderScaler::new(&device, &context, &srv, (w, h)).unwrap();
            let (w, h) = (usize::from(w), usize::from(h));
            let mut output = vec![0; w * h * 4];
            copy_mapped_rows(
                &context,
                scaler.scale_to_staging(&context),
                w,
                h,
                &mut output,
            )
            .unwrap();
            let row = &output[(h / 2 * w) * 4..(h / 2 * w + w) * 4];
            for x in (6..w / 3 - 6).chain(w / 3 + 6..2 * w / 3 - 6) {
                assert!((124..=131).contains(&row[x * 4]), "alias at {w}, {x}");
            }
            // Even when vertical rules fall between output centres, each
            // stroke remains visible. A centred half-size stroke gets contrast.
            for x in (816..1188).step_by(12) {
                let i = x * w / 1200;
                let darkest = (i - 1..=i + 1).map(|j| row[j * 4]).min().unwrap();
                assert!(darkest < 204, "missing rule at {w}, {i}");
                if w == 600 {
                    assert!(darkest < 130);
                }
            }
        }
    }

    #[test]
    fn d3d11_catmull_rom_cas_shader_compiles_and_sharpens_thin_strokes_without_halos() {
        // 48x16 source -> 35x12 target (exact 35/48 = 0.72917x ratio of 3840->2800 tablet downscale!),
        // with a 1px dark vertical stroke (#202020 = 32) at x = 23 on pure white (#ffffff = 255).
        let (sw, sh) = (48u32, 16u32);
        let (dw, dh) = (35u16, 12u16);
        let mut src_pixels = vec![255u8; (sw * sh * 4) as usize];
        for y in 0..sh {
            let idx = ((y * sw + 23) * 4) as usize;
            src_pixels[idx] = 32;
            src_pixels[idx + 1] = 32;
            src_pixels[idx + 2] = 32;
        }

        let Some((device, context, src_srv)) = test_texture(&src_pixels, (sw, sh)) else {
            return;
        };

        let scaler =
            ShaderScaler::new(&device, &context, &src_srv, (dw, dh)).expect("HLSL compile & bind");
        let staging = scaler.scale_to_staging(&context);
        let mut gpu_out = vec![0u8; usize::from(dw) * usize::from(dh) * 4];
        copy_mapped_rows(
            &context,
            staging,
            usize::from(dw),
            usize::from(dh),
            &mut gpu_out,
        )
        .expect("map scaled output");

        // An adaptive stream alternates between two render targets on
        // the same context. Each draw must restore its own viewport/RTV.
        let motion = ShaderScaler::new(&device, &context, &src_srv, (24, 8)).unwrap();
        let mut smaller = vec![0u8; 24 * 8 * 4];
        copy_mapped_rows(
            &context,
            motion.scale_to_staging(&context),
            24,
            8,
            &mut smaller,
        )
        .unwrap();
        assert_eq!(smaller[0], 255);
        let mut restored = vec![0u8; gpu_out.len()];
        copy_mapped_rows(
            &context,
            scaler.scale_to_staging(&context),
            usize::from(dw),
            usize::from(dh),
            &mut restored,
        )
        .unwrap();
        assert_eq!(restored, gpu_out);

        let mut bilin_out = vec![0u8; usize::from(dw) * usize::from(dh) * 4];
        downscale_bgra_bilinear(
            &src_pixels,
            (sw * 4) as usize,
            (sw, sh),
            &mut bilin_out,
            (dw, dh),
        );

        let mid_row = 6usize;
        let mut min_gpu_luma = 255u8;
        let mut min_bilin_luma = 255u8;
        for x in 0..usize::from(dw) {
            let gi = (mid_row * usize::from(dw) + x) * 4;
            let bi = gi;
            min_gpu_luma = min_gpu_luma.min(gpu_out[gi]);
            min_bilin_luma = min_bilin_luma.min(bilin_out[bi]);
            // Far from stroke (x <= 18 or x >= 22): white background must stay 255 with zero ringing/shadow.
            if !(15..=19).contains(&x) {
                assert_eq!(gpu_out[gi], 255, "zero background halo ringing at x={x}");
            }
            assert!(
                gpu_out[gi] >= 32,
                "strict box_min clamp prevents under-shoot below stroke color"
            );
        }
        assert!(
            min_gpu_luma + 30 <= min_bilin_luma,
            "Catmull-Rom + CAS must preserve substantially darker stroke ink ({min_gpu_luma}) than pixel-center bilinear ({min_bilin_luma})"
        );
    }
}
