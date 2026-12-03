use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::protocol::{wl_registry, wl_surface};
use wayland_client::{Connection, Proxy, backend, delegate_noop, globals};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

struct Activation;
impl wayland_client::Dispatch<wl_registry::WlRegistry, globals::GlobalListContents> for Activation {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &globals::GlobalListContents,
        _: &Connection,
        _: &wayland_client::QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Activation: ignore XdgActivationV1);

pub(crate) fn activate_wayland(window: &gpui::Window, token: String) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let (Ok(display), Ok(surface)) = (
        window.display_handle(),
        HasWindowHandle::window_handle(window),
    ) else {
        return Ok(());
    };
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) =
        (display.as_raw(), surface.as_raw())
    else {
        return Ok(());
    };
    // Reuse GPUI's wl_display so the activation request can name its surface.
    // The borrowed display and surface live for the call, and the registry
    // roundtrip dispatches only the separate event queue created below.
    let backend =
        unsafe { backend::Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    let id = unsafe {
        backend::ObjectId::from_ptr(
            wl_surface::WlSurface::interface(),
            surface.surface.as_ptr().cast(),
        )
    }?;
    let surface = wl_surface::WlSurface::from_id(&connection, id)?;
    let (globals, queue) = globals::registry_queue_init::<Activation>(&connection)?;
    let activation: XdgActivationV1 = globals
        .bind(&queue.handle(), 1..=1, ())
        .context("Wayland compositor has no activation protocol")?;
    activation.activate(token, &surface);
    activation.destroy();
    globals.destroy();
    connection.flush()?;
    Ok(())
}
