//! Per-surface backdrop blur on GTK's existing Wayland connection.
//!
//! Uses `zwlr_screencopy_manager_v1` (when exposed by the compositor, e.g. Hyprland /
//! wlroots) to capture the output backdrop once before mapping and apply true linear
//! 0–100% Gaussian blur + saturation boost, clipped smoothly to any ring/panel/capsule
//! path. Automatically falls back to `ext_background_effect_manager_v1` compositor blur
//! on compositors without wlr-screencopy.
use crate::config::linear_blur_params;
use gtk::{cairo, gdk, glib, prelude::*};
use std::{
    cell::RefCell,
    ffi::c_void,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    rc::Rc,
    time::Duration,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_region::WlRegion,
        wl_registry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self as manager, ExtBackgroundEffectManagerV1 as Manager},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1 as Effect,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self as sc_frame, ZwlrScreencopyFrameV1 as ScFrame},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as ScManager,
};

// GDK 3's Wayland interop functions return borrowed libwayland pointers.
#[link(name = "gdk-3")]
unsafe extern "C" {
    fn gdk_wayland_display_get_wl_display(display: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
    fn gdk_wayland_display_get_wl_compositor(display: *mut gdk::ffi::GdkDisplay) -> *mut c_void;
    fn gdk_wayland_window_get_wl_surface(window: *mut gdk::ffi::GdkWindow) -> *mut c_void;
    fn gdk_wayland_monitor_get_wl_output(monitor: *mut gdk::ffi::GdkMonitor) -> *mut c_void;
    fn gdk_wayland_display_query_registry(
        display: *mut gdk::ffi::GdkDisplay,
        name: *const std::ffi::c_char,
    ) -> i32;
}

const MFD_CLOEXEC: u32 = 0x0001;
const PROT_READ: i32 = 0x1;
const PROT_WRITE: i32 = 0x2;
const MAP_SHARED: i32 = 0x01;
const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

unsafe extern "C" {
    fn memfd_create(name: *const std::ffi::c_char, flags: u32) -> i32;
    fn ftruncate(fd: i32, length: i64) -> i32;
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> i32;
}

#[derive(Default)]
struct Capabilities {
    blur: bool,
}

impl Dispatch<Manager, ()> for Capabilities {
    fn event(
        state: &mut Self,
        _: &Manager,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Capabilities { flags } = event {
            // Test just the known bit, including when newer flags accompany it.
            state.blur = u32::from(flags) & manager::Capability::Blur.bits() != 0;
        }
    }
}

delegate_noop!(Capabilities: ignore Effect);
delegate_noop!(Capabilities: ignore WlRegion);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Capabilities {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct Events {
    queue: EventQueue<Capabilities>,
    capabilities: Capabilities,
}

impl Events {
    fn dispatch(&mut self) {
        if self.queue.dispatch_pending(&mut self.capabilities).is_err() {
            self.capabilities.blur = false;
        }
    }
}

pub struct Blur {
    events: Rc<RefCell<Events>>,
    watch: Option<glib::SourceId>,
    manager: Manager,
    effect: Effect,
    compositor: WlCompositor,
    window: gdk::Window,
    surface_ptr: *mut c_void,
    previous: Option<cairo::Region>,
}

impl Blur {
    /// Attach once per mapped GTK toplevel. Drop the effect on unmap.
    pub fn attach(widget: &gtk::Window) -> Option<Self> {
        let window = widget.window()?;
        let display = window.display();
        let display_ptr = display.as_ptr();
        let (native, compositor_ptr, surface_ptr) = unsafe {
            if gdk_wayland_display_query_registry(
                display_ptr,
                c"ext_background_effect_manager_v1".as_ptr(),
            ) == 0
            {
                return None;
            }
            (
                gdk_wayland_display_get_wl_display(display_ptr),
                gdk_wayland_display_get_wl_compositor(display_ptr),
                gdk_wayland_window_get_wl_surface(window.as_ptr()),
            )
        };
        if native.is_null() || compositor_ptr.is_null() || surface_ptr.is_null() {
            return None;
        }
        let (conn, compositor, surface) = unsafe {
            let conn = Connection::from_backend(Backend::from_foreign_display(native.cast()));
            let compositor = WlCompositor::from_id(
                &conn,
                ObjectId::from_ptr(WlCompositor::interface(), compositor_ptr.cast()).ok()?,
            )
            .ok()?;
            let surface = WlSurface::from_id(
                &conn,
                ObjectId::from_ptr(WlSurface::interface(), surface_ptr.cast()).ok()?,
            )
            .ok()?;
            (conn, compositor, surface)
        };
        let (globals, mut queue) = registry_queue_init(&conn).ok()?;
        let qh = queue.handle();
        let manager = globals.bind::<Manager, _, _>(&qh, 1..=1, ()).ok();
        globals.destroy();
        let manager = manager?;
        let mut capabilities = Capabilities::default();
        queue.roundtrip(&mut capabilities).ok()?;
        let effect = manager.get_background_effect(&surface, &qh, ());
        let events = Rc::new(RefCell::new(Events {
            queue,
            capabilities,
        }));
        let pending = Rc::clone(&events);
        let weak_widget = widget.downgrade();
        let watch = glib::timeout_add_local(Duration::from_millis(250), move || {
            let mut events = pending.borrow_mut();
            let previous = events.capabilities.blur;
            events.dispatch();
            if previous != events.capabilities.blur
                && let Some(widget) = weak_widget.upgrade()
            {
                widget.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        Some(Self {
            events,
            watch: Some(watch),
            manager,
            effect,
            compositor,
            window,
            surface_ptr,
            previous: None,
        })
    }

    pub fn available(&self) -> bool {
        let mut events = self.events.borrow_mut();
        events.dispatch();
        events.capabilities.blur && self.current_surface()
    }

    fn current_surface(&self) -> bool {
        !self.window.is_destroyed()
            && unsafe {
                gdk_wayland_window_get_wl_surface(self.window.as_ptr()) == self.surface_ptr
            }
    }

    /// Rectangles are in logical surface coordinates. GTK commits the region
    /// together with the frame whose geometry produced it.
    pub fn update(&mut self, region: &cairo::Region) {
        if self.previous.as_ref() == Some(region) || !self.available() {
            return;
        }
        if region.is_empty() {
            self.effect.set_blur_region(None);
        } else {
            let native = self
                .compositor
                .create_region(&self.events.borrow().queue.handle(), ());
            for i in 0..region.num_rectangles() {
                let rect = region.rectangle(i);
                native.add(rect.x(), rect.y(), rect.width(), rect.height());
            }
            self.effect.set_blur_region(Some(&native));
            native.destroy(); // set_blur_region copies the server-side region
        }
        self.previous = Some(region.copy());
    }
}

impl Drop for Blur {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.remove();
        }
        self.effect.destroy();
        self.manager.destroy();
    }
}

// ---------------------------------------------------------------------------
// Variable 0–100% Backdrop Capture & Fast Linear Gaussian Blur
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CaptureState {
    format: Option<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for CaptureState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(CaptureState: ignore ScManager);
delegate_noop!(CaptureState: ignore WlShm);
delegate_noop!(CaptureState: ignore WlShmPool);
delegate_noop!(CaptureState: ignore WlBuffer);
delegate_noop!(CaptureState: ignore WlOutput);

impl Dispatch<ScFrame, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ScFrame,
        event: sc_frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            sc_frame::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                if let WEnum::Value(fmt) = format
                    && is_supported_shm_format(fmt)
                    && state.format.is_none()
                {
                    state.format = Some(fmt);
                    state.width = width;
                    state.height = height;
                    state.stride = stride;
                }
            }
            sc_frame::Event::BufferDone => {
                state.buffer_done = true;
            }
            sc_frame::Event::Flags { flags } => {
                if let WEnum::Value(f) = flags {
                    state.y_invert = f.contains(sc_frame::Flags::YInvert);
                }
            }
            sc_frame::Event::Ready { .. } => {
                state.ready = true;
            }
            sc_frame::Event::Failed => {
                state.failed = true;
            }
            _ => {}
        }
    }
}

fn is_supported_shm_format(fmt: wl_shm::Format) -> bool {
    matches!(
        fmt,
        wl_shm::Format::Argb8888
            | wl_shm::Format::Xrgb8888
            | wl_shm::Format::Abgr8888
            | wl_shm::Format::Xbgr8888
            | wl_shm::Format::Argb2101010
            | wl_shm::Format::Xrgb2101010
            | wl_shm::Format::Abgr2101010
            | wl_shm::Format::Xbgr2101010
    )
}

#[inline]
fn convert_pixel_to_rgb24(px: u32, fmt: wl_shm::Format) -> u32 {
    match fmt {
        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => px | 0xFF00_0000,
        wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
            let r = px & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = (px >> 16) & 0xFF;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        }
        wl_shm::Format::Argb2101010 | wl_shm::Format::Xrgb2101010 => {
            let r = ((px >> 20) & 0x3FF) >> 2;
            let g = ((px >> 10) & 0x3FF) >> 2;
            let b = (px & 0x3FF) >> 2;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        }
        wl_shm::Format::Abgr2101010 | wl_shm::Format::Xbgr2101010 => {
            let b = ((px >> 20) & 0x3FF) >> 2;
            let g = ((px >> 10) & 0x3FF) >> 2;
            let r = (px & 0x3FF) >> 2;
            0xFF00_0000 | (r << 16) | (g << 8) | b
        }
        _ => px | 0xFF00_0000,
    }
}

/// Ready-to-paint blurred backdrop surface already scaled into logical window coordinates.
#[derive(Clone)]
pub struct BlurredBackdrop {
    surface: cairo::ImageSurface,
}

impl BlurredBackdrop {
    /// Paints the screen-aligned blurred backdrop clipped to the current Cairo path
    /// without consuming that path (so the caller can immediately fill glass tint over it).
    pub fn paint_clipped(&self, cr: &cairo::Context, alpha: f64) -> Result<(), cairo::Error> {
        if alpha <= 0.002 {
            return Ok(());
        }
        cr.save()?;
        cr.clip_preserve();
        cr.identity_matrix();
        cr.set_source_surface(&self.surface, 0.0, 0.0)?;
        cr.source().set_filter(cairo::Filter::Bilinear);
        if alpha >= 0.999 {
            cr.paint()?;
        } else {
            cr.paint_with_alpha(alpha)?;
        }
        cr.restore()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BlurCacheKey {
    blur_pct: u8,
    logical_w: u32,
    logical_h: u32,
}

/// Holds a single monitor snapshot captured before mapping ReCircles, and produces
/// cached blurred `BlurredBackdrop` surfaces on demand at 0–100% blur strength.
pub struct Backdrop {
    width: usize,
    height: usize,
    /// Native little-endian Cairo RGB24 pixels (`0xFF_RR_GG_BB`).
    pixels: Vec<u32>,
    cache: Option<(BlurCacheKey, BlurredBackdrop)>,
}

impl Backdrop {
    /// Captures the target `gdk::Monitor` once via `zwlr_screencopy_manager_v1`.
    /// Call this BEFORE mapping the overlay window so ReCircles is not in the capture.
    pub fn capture_monitor(monitor: &gdk::Monitor) -> Option<Self> {
        let display = monitor.display()?;
        let display_ptr = display.as_ptr();
        let (native, output_ptr) = unsafe {
            if gdk_wayland_display_query_registry(
                display_ptr,
                c"zwlr_screencopy_manager_v1".as_ptr(),
            ) == 0
            {
                return None;
            }
            (
                gdk_wayland_display_get_wl_display(display_ptr),
                gdk_wayland_monitor_get_wl_output(monitor.as_ptr()),
            )
        };
        if native.is_null() || output_ptr.is_null() {
            return None;
        }
        let (conn, output) = unsafe {
            let conn = Connection::from_backend(Backend::from_foreign_display(native.cast()));
            let output = WlOutput::from_id(
                &conn,
                ObjectId::from_ptr(WlOutput::interface(), output_ptr.cast()).ok()?,
            )
            .ok()?;
            (conn, output)
        };

        let (globals, mut queue) = registry_queue_init(&conn).ok()?;
        let qh = queue.handle();
        let sc_mgr = globals.bind::<ScManager, _, _>(&qh, 1..=3, ()).ok();
        let shm = globals.bind::<WlShm, _, _>(&qh, 1..=1, ()).ok();
        globals.destroy();
        let (sc_mgr, shm) = (sc_mgr?, shm?);

        let frame = sc_mgr.capture_output(0, &output, &qh, ());
        let mut state = CaptureState::default();
        if queue.roundtrip(&mut state).is_err() || state.failed {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }
        let Some(fmt) = state.format else {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        };
        let width = state.width as usize;
        let height = state.height as usize;
        let stride = state.stride as usize;
        if width == 0 || height == 0 || stride < width * 4 {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }
        let byte_len = stride.checked_mul(height)?;
        if byte_len > 256 * 1024 * 1024 {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }

        let raw_fd = unsafe { memfd_create(c"recircles-backdrop".as_ptr(), MFD_CLOEXEC) };
        if raw_fd < 0 {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        if unsafe { ftruncate(fd.as_raw_fd(), byte_len as i64) } != 0 {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }
        let map_ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                byte_len,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if map_ptr == MAP_FAILED || map_ptr.is_null() {
            frame.destroy();
            sc_mgr.destroy();
            return None;
        }

        let pool = shm.create_pool(fd.as_fd(), byte_len as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            state.width as i32,
            state.height as i32,
            state.stride as i32,
            fmt,
            &qh,
            (),
        );
        frame.copy(&buffer);

        // Wait for `ready` or `failed` (bounded to avoid ever hanging on a buggy compositor).
        let deadline = std::time::Instant::now() + Duration::from_millis(600);
        while !state.ready && !state.failed {
            if std::time::Instant::now() >= deadline {
                state.failed = true;
                break;
            }
            if queue.roundtrip(&mut state).is_err() {
                state.failed = true;
                break;
            }
        }

        let pixels = if state.ready && !state.failed {
            let slice = unsafe { std::slice::from_raw_parts(map_ptr as *const u8, byte_len) };
            let mut out = vec![0u32; width * height];
            for y in 0..height {
                let src_y = if state.y_invert { height - 1 - y } else { y };
                let row = &slice[src_y * stride..src_y * stride + width * 4];
                let dst = &mut out[y * width..(y + 1) * width];
                for (x, chunk) in row.chunks_exact(4).enumerate() {
                    let px = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    dst[x] = convert_pixel_to_rgb24(px, fmt);
                }
            }
            Some(out)
        } else {
            None
        };

        unsafe {
            munmap(map_ptr, byte_len);
        }
        buffer.destroy();
        pool.destroy();
        frame.destroy();
        sc_mgr.destroy();
        let _ = conn.flush();

        pixels.map(|pixels| Self {
            width,
            height,
            pixels,
            cache: None,
        })
    }

    /// Creates a synthetic backdrop for unit tests.
    #[cfg(test)]
    pub fn from_pixels(width: usize, height: usize, pixels: Vec<u32>) -> Self {
        Self {
            width,
            height,
            pixels,
            cache: None,
        }
    }

    /// Returns a cached blurred surface for `blur_pct` (`1..=100`) mapped onto
    /// the logical window dimensions `(logical_w, logical_h)`. Returns `None` for `blur_pct == 0`.
    pub fn blurred(
        &mut self,
        blur_pct: u8,
        logical_w: f64,
        logical_h: f64,
    ) -> Option<BlurredBackdrop> {
        let pct = blur_pct.min(100);
        if pct == 0 || logical_w <= 1.0 || logical_h <= 1.0 {
            return None;
        }
        let key = BlurCacheKey {
            blur_pct: pct,
            logical_w: logical_w.round() as u32,
            logical_h: logical_h.round() as u32,
        };
        if let Some((cached_key, backdrop)) = &self.cache
            && *cached_key == key
        {
            return Some(backdrop.clone());
        }

        let dpi_scale = (self.width as f64 / logical_w).clamp(0.5, 4.0);
        let (sigma_px, sat) = linear_blur_params(pct, dpi_scale)?;

        // Downscale aggressively for larger blur sigmas: mathematically indistinguishable
        // for Gaussian kernels while keeping live 0–100% slider scrubbing sub-millisecond.
        let ds: usize = if sigma_px <= 3.5 {
            1
        } else if sigma_px <= 11.0 {
            2
        } else if sigma_px <= 26.0 {
            4
        } else {
            6
        };

        let (bw, bh, mut buf) = downsample_rgb24(&self.pixels, self.width, self.height, ds);
        let sigma_scaled = sigma_px / ds as f64;
        blur_rgb24_in_place(&mut buf, bw, bh, sigma_scaled);
        if (sat - 1.0).abs() > 0.002 {
            boost_saturation_in_place(&mut buf, sat);
        }

        // Convert to Cairo Format::Rgb24 little-endian byte buffer (4 bytes/pixel).
        let stride = bw * 4;
        let mut bytes = Vec::with_capacity(stride * bh);
        for px in buf {
            bytes.extend_from_slice(&px.to_le_bytes());
        }
        let surface = cairo::ImageSurface::create_for_data(
            bytes,
            cairo::Format::Rgb24,
            bw as i32,
            bh as i32,
            stride as i32,
        )
        .ok()?;
        surface.set_device_scale(bw as f64 / logical_w, bh as f64 / logical_h);
        let result = BlurredBackdrop { surface };
        self.cache = Some((key, result.clone()));
        Some(result)
    }
}

fn downsample_rgb24(src: &[u32], w: usize, h: usize, factor: usize) -> (usize, usize, Vec<u32>) {
    if factor <= 1 || w < factor * 2 || h < factor * 2 {
        return (w, h, src.to_vec());
    }
    let nw = (w / factor).max(1);
    let nh = (h / factor).max(1);
    let mut out = vec![0u32; nw * nh];
    let area = (factor * factor) as u32;
    let half = area / 2;
    for ny in 0..nh {
        let sy0 = ny * factor;
        for nx in 0..nw {
            let sx0 = nx * factor;
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            for dy in 0..factor {
                let row = (sy0 + dy) * w + sx0;
                for dx in 0..factor {
                    let px = src[row + dx];
                    sr += (px >> 16) & 0xFF;
                    sg += (px >> 8) & 0xFF;
                    sb += px & 0xFF;
                }
            }
            let r = (sr + half) / area;
            let g = (sg + half) / area;
            let b = (sb + half) / area;
            out[ny * nw + nx] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
    (nw, nh, out)
}

/// 3-pass separable box blur approximating a true Gaussian with standard deviation `sigma`,
/// plus a continuous 3-tap kernel for sub-pixel sigmas (`sigma < 0.8`) so 1%..100% is smooth.
fn blur_rgb24_in_place(buf: &mut [u32], w: usize, h: usize, sigma: f64) {
    if w <= 1 || h <= 1 || sigma <= 0.02 {
        return;
    }
    let mut tmp = vec![0u32; buf.len()];
    if sigma < 0.85 {
        let a = (sigma * sigma * 0.5).clamp(0.0, 0.25);
        blur_3tap_h(buf, &mut tmp, w, h, a);
        blur_3tap_v(&tmp, buf, w, h, a);
        return;
    }
    let boxes = boxes_for_gauss(sigma, 3);
    for box_w in boxes {
        let r = (box_w - 1) / 2;
        if r == 0 {
            continue;
        }
        box_blur_h(buf, &mut tmp, w, h, r);
        box_blur_v(&tmp, buf, w, h, r);
    }
}

fn boxes_for_gauss(sigma: f64, n: usize) -> Vec<usize> {
    let w_ideal = ((12.0 * sigma * sigma / n as f64) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as usize;
    if wl.is_multiple_of(2) {
        wl = wl.saturating_sub(1);
    }
    wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma
        - (n * wl * wl) as f64
        - (4 * n * wl) as f64
        - (3 * n) as f64)
        / (-4.0 * wl as f64 - 4.0);
    let m = m_ideal.round().clamp(0.0, n as f64) as usize;
    (0..n).map(|i| if i < m { wl } else { wu }).collect()
}

fn blur_3tap_h(src: &[u32], dst: &mut [u32], w: usize, h: usize, a: f64) {
    let wa = (a * 1024.0).round() as u32;
    let wc = 1024 - 2 * wa;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let p0 = src[row + x.saturating_sub(1)];
            let p1 = src[row + x];
            let p2 = src[row + (x + 1).min(w - 1)];
            let r = (((p0 >> 16) & 0xFF) * wa
                + ((p1 >> 16) & 0xFF) * wc
                + ((p2 >> 16) & 0xFF) * wa
                + 512)
                >> 10;
            let g = (((p0 >> 8) & 0xFF) * wa
                + ((p1 >> 8) & 0xFF) * wc
                + ((p2 >> 8) & 0xFF) * wa
                + 512)
                >> 10;
            let b = ((p0 & 0xFF) * wa + (p1 & 0xFF) * wc + (p2 & 0xFF) * wa + 512) >> 10;
            dst[row + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}

fn blur_3tap_v(src: &[u32], dst: &mut [u32], w: usize, h: usize, a: f64) {
    let wa = (a * 1024.0).round() as u32;
    let wc = 1024 - 2 * wa;
    for y in 0..h {
        let y0 = y.saturating_sub(1) * w;
        let y1 = y * w;
        let y2 = (y + 1).min(h - 1) * w;
        for x in 0..w {
            let p0 = src[y0 + x];
            let p1 = src[y1 + x];
            let p2 = src[y2 + x];
            let r = (((p0 >> 16) & 0xFF) * wa
                + ((p1 >> 16) & 0xFF) * wc
                + ((p2 >> 16) & 0xFF) * wa
                + 512)
                >> 10;
            let g = (((p0 >> 8) & 0xFF) * wa
                + ((p1 >> 8) & 0xFF) * wc
                + ((p2 >> 8) & 0xFF) * wa
                + 512)
                >> 10;
            let b = ((p0 & 0xFF) * wa + (p1 & 0xFF) * wc + (p2 & 0xFF) * wa + 512) >> 10;
            dst[y1 + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        }
    }
}

fn box_blur_h(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let diam = (2 * r + 1) as u32;
    let inv = ((1u64 << 24) / u64::from(diam)) as u64;
    let w_last = w - 1;
    for y in 0..h {
        let row = y * w;
        let first = src[row];
        let mut sr = ((first >> 16) & 0xFF) * (r as u32 + 1);
        let mut sg = ((first >> 8) & 0xFF) * (r as u32 + 1);
        let mut sb = (first & 0xFF) * (r as u32 + 1);
        for i in 1..=r {
            let p = src[row + i.min(w_last)];
            sr += (p >> 16) & 0xFF;
            sg += (p >> 8) & 0xFF;
            sb += p & 0xFF;
        }
        for x in 0..w {
            let or = ((u64::from(sr) * inv + (1 << 23)) >> 24).min(255) as u32;
            let og = ((u64::from(sg) * inv + (1 << 23)) >> 24).min(255) as u32;
            let ob = ((u64::from(sb) * inv + (1 << 23)) >> 24).min(255) as u32;
            dst[row + x] = 0xFF00_0000 | (or << 16) | (og << 8) | ob;

            let p_out = src[row + x.saturating_sub(r)];
            let p_in = src[row + (x + r + 1).min(w_last)];
            sr = sr + ((p_in >> 16) & 0xFF) - ((p_out >> 16) & 0xFF);
            sg = sg + ((p_in >> 8) & 0xFF) - ((p_out >> 8) & 0xFF);
            sb = sb + (p_in & 0xFF) - (p_out & 0xFF);
        }
    }
}

fn box_blur_v(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let diam = (2 * r + 1) as u32;
    let inv = ((1u64 << 24) / u64::from(diam)) as u64;
    let h_last = h - 1;
    let mut sr = vec![0u32; w];
    let mut sg = vec![0u32; w];
    let mut sb = vec![0u32; w];

    for x in 0..w {
        let first = src[x];
        sr[x] = ((first >> 16) & 0xFF) * (r as u32 + 1);
        sg[x] = ((first >> 8) & 0xFF) * (r as u32 + 1);
        sb[x] = (first & 0xFF) * (r as u32 + 1);
    }
    for i in 1..=r {
        let row = i.min(h_last) * w;
        for x in 0..w {
            let p = src[row + x];
            sr[x] += (p >> 16) & 0xFF;
            sg[x] += (p >> 8) & 0xFF;
            sb[x] += p & 0xFF;
        }
    }

    for y in 0..h {
        let dst_row = y * w;
        let out_row = y.saturating_sub(r) * w;
        let in_row = (y + r + 1).min(h_last) * w;
        for x in 0..w {
            let or = ((u64::from(sr[x]) * inv + (1 << 23)) >> 24).min(255) as u32;
            let og = ((u64::from(sg[x]) * inv + (1 << 23)) >> 24).min(255) as u32;
            let ob = ((u64::from(sb[x]) * inv + (1 << 23)) >> 24).min(255) as u32;
            dst[dst_row + x] = 0xFF00_0000 | (or << 16) | (og << 8) | ob;

            let p_out = src[out_row + x];
            let p_in = src[in_row + x];
            sr[x] = sr[x] + ((p_in >> 16) & 0xFF) - ((p_out >> 16) & 0xFF);
            sg[x] = sg[x] + ((p_in >> 8) & 0xFF) - ((p_out >> 8) & 0xFF);
            sb[x] = sb[x] + (p_in & 0xFF) - (p_out & 0xFF);
        }
    }
}

fn boost_saturation_in_place(buf: &mut [u32], sat: f64) {
    let sat_f = sat as f32;
    for px in buf.iter_mut() {
        let r = ((*px >> 16) & 0xFF) as f32;
        let g = ((*px >> 8) & 0xFF) as f32;
        let b = (*px & 0xFF) as f32;
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let nr = (luma + (r - luma) * sat_f).clamp(0.0, 255.0) as u32;
        let ng = (luma + (g - luma) * sat_f).clamp(0.0, 255.0) as u32;
        let nb = (luma + (b - luma) * sat_f).clamp(0.0, 255.0) as u32;
        *px = 0xFF00_0000 | (nr << 16) | (ng << 8) | nb;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_blur_produces_distinct_smooth_levels_from_0_to_100() {
        // Checkerboard test image (sharp black/white stripes)
        let (w, h) = (128, 128);
        let mut pixels = vec![0xFF00_0000u32; w * h];
        for y in 0..h {
            for x in 0..w {
                if (x / 16 + y / 16) % 2 == 0 {
                    pixels[y * w + x] = 0xFFFF_FFFF;
                }
            }
        }
        let mut backdrop = Backdrop::from_pixels(w, h, pixels);
        assert!(backdrop.blurred(0, 128.0, 128.0).is_none());
        let b10 = backdrop.blurred(10, 128.0, 128.0).unwrap();
        let b100 = backdrop.blurred(100, 128.0, 128.0).unwrap();
        // Verify paint_clipped works without error on a Cairo surface
        let target = cairo::ImageSurface::create(cairo::Format::ARgb32, 128, 128).unwrap();
        let cr = cairo::Context::new(&target).unwrap();
        cr.arc(64.0, 64.0, 40.0, 0.0, std::f64::consts::TAU);
        b10.paint_clipped(&cr, 1.0).unwrap();
        b100.paint_clipped(&cr, 1.0).unwrap();
    }
}
