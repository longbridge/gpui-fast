//! Keeps a window alive when its renderer fails to resize or to recover from a lost device.
//!
//! Upstream treats any failed resize as a lost device, and panics when a window's renderer
//! cannot be rebuilt on the devices the session recreated. Both crash in the field:
//!
//! - a resize that runs out of memory (`E_OUTOFMEMORY`) on a healthy device invalidates the
//!   devices, and the rebuild then allocates the same size and fails the same way;
//! - after a GPU reset (`DXGI_ERROR_DEVICE_RESET`), the renderer's retries all reuse the one set
//!   of devices the session recreated, which a driver still recovering may lose again;
//! - after a GPU reset, `CreateSwapChainForHwnd` fails with `E_ACCESSDENIED` for as long as the
//!   window's old flip model swap chain exists. D3D11 destroys a released swap chain when its
//!   context is flushed or its device goes away, and a removed device no longer flushes. A failed
//!   rebuild kept the renderer's old pipelines, globals and atlas, and with them the old device
//!   and swap chain, so every later attempt failed the same way.
//!
//! So a resize is retried at the next frame unless the device is lost, a failed rebuild asks the
//! session's device monitor for new devices a few times before giving up, and a renderer left
//! without its devices or render target skips drawing instead of unwrapping them. Every window
//! shares the lost device, so all of them let go of it before the first one is rebuilt.
//!
//! The window side (frame requests, the `WM_GPUI_GPU_DEVICE_LOST` handler) lives in
//! `gpui_windows::fast::device_recovery`.

use std::sync::atomic::Ordering;

use anyhow::{Context as _, Error, Result};
use gpui::{DevicePixels, Size};

use crate::directx_renderer::{DirectXGlobalElements, DirectXRenderPipelines};
use crate::{D3D11Renderer, D3D11Session};

/// How many times in a row a window asks for new devices before it gives up.
const MAX_FAILED_RECOVERIES: u32 = 5;

#[derive(Default)]
pub struct RecoveryState {
    /// Rebuilds that failed since the window last recovered.
    failed_recoveries: u32,
    /// The size a failed resize left the renderer without buffers for.
    pending_resize: Option<Size<DevicePixels>>,
}

impl RecoveryState {
    fn recovered(&mut self) {
        self.failed_recoveries = 0;
        self.pending_resize = None;
    }

    /// Counts a failed rebuild; `false` once the window has used up its attempts.
    fn failed(&mut self) -> bool {
        self.failed_recoveries += 1;
        self.failed_recoveries < MAX_FAILED_RECOVERIES
    }
}

/// Forwarded to by `D3D11Renderer::resize`: invalidates the devices only when the resize
/// failed because the device is lost, and otherwise keeps the size to retry at the next frame.
pub(crate) fn resize(renderer: &mut D3D11Renderer, size: Size<DevicePixels>) {
    if renderer.fast_recovery.pending_resize.is_some() {
        // `try_resize` skips the size it already holds, and it records the size before resizing.
        renderer.width = 0;
    }
    let Err(error) = renderer.try_resize(size) else {
        renderer.fast_recovery.pending_resize = None;
        return;
    };
    if is_device_lost(renderer) {
        log::error!("Failed to resize renderer, invalidating devices: {error:#}");
        renderer.fast_recovery.pending_resize = None;
        renderer.invalidate_devices.store(true, Ordering::Release);
    } else {
        log::error!(
            "Failed to resize renderer to {}x{}, retrying at the next frame: {error:#}",
            size.width.0,
            size.height.0
        );
        renderer.fast_recovery.pending_resize = Some(size);
    }
}

/// Whether a failed resize is waiting to be retried at the next frame.
pub fn pending_resize(renderer: &D3D11Renderer) -> bool {
    renderer.fast_recovery.pending_resize.is_some()
}

/// Retries a resize that failed; called before drawing a frame.
pub fn retry_resize(renderer: &mut D3D11Renderer) {
    if let Some(size) = renderer.fast_recovery.pending_resize {
        resize(renderer, size);
    }
}

/// Drops everything the renderer holds of a lost device, moving what it cannot be without to
/// the session's new devices. Called for every window before any of them is rebuilt with
/// [`recover`]; until then the renderer skips drawing.
pub fn release_lost_device(session: &D3D11Session, renderer: &mut D3D11Renderer) -> Result<()> {
    let new = &session.devices;
    crate::fast::layers::release_tiles(renderer);
    crate::fast::composition::release(renderer);
    renderer.resources = None;
    renderer.direct_composition = None;
    crate::fast::draw_state::DrawState::forget(&mut renderer.fast_frame.state);
    crate::fast::frame::FrameState::adapter_changed(
        &mut renderer.fast_frame,
        &renderer.atlas,
        &new.adapter,
    );
    renderer.fast_partial = crate::fast::partial::Partial::for_adapter(&new.adapter);
    renderer
        .atlas
        .handle_device_lost(&new.device, &new.device_context);
    let moved = move_pipelines(session, renderer);
    if let Some(lost) = renderer.devices.take() {
        unsafe {
            lost.device_context.OMSetRenderTargets(None, None);
            lost.device_context.ClearState();
            lost.device_context.Flush();
        }
    }
    moved
}

fn move_pipelines(session: &D3D11Session, renderer: &mut D3D11Renderer) -> Result<()> {
    let device = &session.devices.device;
    renderer.globals =
        DirectXGlobalElements::new(device).context("Creating DirectXGlobalElements")?;
    renderer.pipelines =
        DirectXRenderPipelines::new(device).context("Creating DirectXRenderPipelines")?;
    Ok(())
}

/// Rebuilds the renderer on the session's new devices, and returns whether it can draw again.
/// A failed rebuild asks the device monitor for new devices again, up to
/// `MAX_FAILED_RECOVERIES` times in a row, and then panics.
pub fn recover(session: &D3D11Session, renderer: &mut D3D11Renderer) -> bool {
    let Err(error) = session.recover_renderer(renderer) else {
        renderer.fast_recovery.recovered();
        return true;
    };
    let device_lost = unsafe { session.devices.device.GetDeviceRemovedReason() }.err();
    let retry = renderer.fast_recovery.failed();
    log::error!(
        "Failed to recover renderer from lost device (attempt {} of {MAX_FAILED_RECOVERIES}), \
         new device lost: {device_lost:?}: {error:#}",
        renderer.fast_recovery.failed_recoveries,
    );
    if !retry {
        recovery_failed(error);
    }
    renderer.invalidate_devices.store(true, Ordering::Release);
    false
}

/// Whether the renderer has the devices and the render target a frame draws with: a failed
/// rebuild or resize leaves it without them until it recovers.
pub fn can_draw(renderer: &D3D11Renderer) -> bool {
    renderer.devices.is_some()
        && renderer
            .resources
            .as_ref()
            .is_some_and(|resources| resources.render_target_view.is_some())
}

/// Panics with the whole chain of `error`, which names the step that failed and its `HRESULT`.
pub fn recovery_failed(error: Error) -> ! {
    panic!("Device lost: {error:#}");
}

fn is_device_lost(renderer: &D3D11Renderer) -> bool {
    renderer
        .devices
        .as_ref()
        .is_none_or(|devices| unsafe { devices.device.GetDeviceRemovedReason() }.is_err())
}

#[cfg(test)]
mod tests {
    use std::mem::ManuallyDrop;

    use anyhow::Result;
    use windows::{
        Win32::{
            Foundation::HWND,
            Graphics::Direct3D11::ID3D11Device,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
            },
        },
        core::{Interface, w},
    };

    use super::{MAX_FAILED_RECOVERIES, RecoveryState, can_draw, release_lost_device};
    use crate::{D3D11Renderer, D3D11Session, FontRenderingParams};

    fn hidden_window() -> Result<HWND> {
        Ok(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("device recovery"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )
        }?)
    }

    /// A renderer that presents to the window itself, not through DirectComposition: only
    /// these are refused a second swap chain.
    fn renderer(session: &D3D11Session, hwnd: HWND) -> Result<D3D11Renderer> {
        session.create_renderer(
            hwnd,
            FontRenderingParams {
                gamma_ratios: [0.; 4],
                grayscale_enhanced_contrast: 1.,
                subpixel_enhanced_contrast: 0.5,
                is_bgr: false,
            },
        )
    }

    /// The references held on `device`, by its children in use too.
    fn references(device: &ID3D11Device) -> u32 {
        let device = ManuallyDrop::new(device.clone());
        unsafe { (Interface::vtable(&*device).base__.Release)(device.as_raw()) }
    }

    #[test]
    fn windows_let_go_of_a_lost_device_before_any_is_rebuilt() -> Result<()> {
        let lost = D3D11Session::new(true)?;
        let unused = references(&lost.devices.device);
        let windows = [hidden_window()?, hidden_window()?];
        let mut renderers = [renderer(&lost, windows[0])?, renderer(&lost, windows[1])?];
        assert!(references(&lost.devices.device) > unused);

        let recovered = D3D11Session::new(true)?;
        for renderer in &mut renderers {
            release_lost_device(&recovered, renderer)?;
            assert!(!can_draw(renderer));
        }
        assert_eq!(references(&lost.devices.device), unused);

        for renderer in &mut renderers {
            recovered.recover_renderer(renderer)?;
            assert!(can_draw(renderer));
        }
        drop(renderers);
        for hwnd in windows {
            unsafe { DestroyWindow(hwnd) }?;
        }
        Ok(())
    }

    #[test]
    fn a_failed_rebuild_keeps_nothing_of_the_lost_device() -> Result<()> {
        let lost = D3D11Session::new(true)?;
        let unused = references(&lost.devices.device);
        let hwnd = hidden_window()?;
        let mut renderer = renderer(&lost, hwnd)?;
        // No swap chain can be created for a window that is gone.
        unsafe { DestroyWindow(hwnd) }?;

        let recovered = D3D11Session::new(true)?;
        release_lost_device(&recovered, &mut renderer)?;
        assert!(recovered.recover_renderer(&mut renderer).is_err());
        assert_eq!(references(&lost.devices.device), unused);
        Ok(())
    }

    #[test]
    fn a_window_gives_up_after_its_failed_recoveries() {
        let mut state = RecoveryState::default();
        for _ in 1..MAX_FAILED_RECOVERIES {
            assert!(state.failed());
        }
        assert!(!state.failed());
    }

    #[test]
    fn recovering_resets_the_attempts() {
        let mut state = RecoveryState::default();
        for _ in 1..MAX_FAILED_RECOVERIES {
            assert!(state.failed());
        }
        state.recovered();
        assert!(state.failed());
    }
}
