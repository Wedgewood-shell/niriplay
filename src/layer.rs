use anyhow::{Context, Result, anyhow, bail, ensure};
use sdl3::{
    VideoSubsystem,
    sys::{properties::*, video::*},
    video::Window,
};
use std::ptr;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{Backend, ObjectId},
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_region::WlRegion,
        wl_registry::WlRegistry,
        wl_surface::WlSurface,
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer as Role, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use crate::{niri, toplevel};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1},
};

#[derive(Default)]
struct State {
    size: Option<(u32, u32)>,
    closed: bool,
    toplevels: toplevel::Windows,
}

delegate_noop!(State: ignore WlCompositor);
delegate_noop!(State: ignore WlRegion);
delegate_noop!(State: ignore ZwlrLayerShellV1);
delegate_noop!(State: ignore WlSurface);

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer.ack_configure(serial);
                if width > 0 && height > 0 {
                    state.size = Some((width, height));
                }
            }
            zwlr_layer_surface_v1::Event::Closed => state.closed = true,
            _ => (),
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        s: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            s.toplevels.outputs.insert(output.id(), name);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    wayland_client::event_created_child!(State, ZwlrForeignToplevelManagerV1, [manager::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ())]);

    fn event(
        _: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        _: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        s: &mut Self,
        window: &ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = window.id();
        if matches!(event, handle::Event::Closed) {
            s.toplevels.windows.remove(&id);
            window.destroy();
            return;
        }
        let w = s.toplevels.windows.entry(id).or_default();
        match event {
            handle::Event::Title { title } => w.title = Some(title),
            handle::Event::AppId { app_id } => w.app_id = Some(app_id),
            handle::Event::OutputEnter { output } => {
                w.outputs.insert(output.id());
            }
            handle::Event::OutputLeave { output } => {
                w.outputs.remove(&output.id());
            }
            handle::Event::State { state } => w.update_state(&state),
            _ => (),
        }
    }
}

// This custom role keeps the SDL window and its display alive until the
// Wayland role and foreign event queue have been destroyed.
pub struct Layer {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    compositor: WlCompositor,
    surface: WlSurface,
    role: ZwlrLayerSurfaceV1,
    output: Option<String>,
    _window: Window,
}

impl Layer {
    pub fn new(
        video: VideoSubsystem,
        output: Option<String>,
    ) -> Result<(sdl3::render::WindowCanvas, Self)> {
        ensure!(
            video.current_video_driver() == "wayland",
            "Niriplay requires SDL's Wayland video driver"
        );
        // SAFETY: properties are copied by SDL and the Window takes unique ownership of raw.
        let (mut canvas, conn, surface) = unsafe {
            let props = SDL_CreateProperties();
            ensure!(props.0 != 0, "SDL property set: {}", sdl3::get_error());
            let ok =
                SDL_SetStringProperty(
                    props,
                    SDL_PROP_WINDOW_CREATE_TITLE_STRING,
                    c"Niriplay".as_ptr(),
                ) && SDL_SetBooleanProperty(
                    props,
                    SDL_PROP_WINDOW_CREATE_WAYLAND_SURFACE_ROLE_CUSTOM_BOOLEAN,
                    true,
                ) && SDL_SetBooleanProperty(
                    props,
                    SDL_PROP_WINDOW_CREATE_HIGH_PIXEL_DENSITY_BOOLEAN,
                    true,
                ) && SDL_SetBooleanProperty(props, SDL_PROP_WINDOW_CREATE_OPENGL_BOOLEAN, true)
                    && SDL_SetBooleanProperty(
                        props,
                        SDL_PROP_WINDOW_CREATE_TRANSPARENT_BOOLEAN,
                        true,
                    )
                    && SDL_SetNumberProperty(props, SDL_PROP_WINDOW_CREATE_WIDTH_NUMBER, 640)
                    && SDL_SetNumberProperty(props, SDL_PROP_WINDOW_CREATE_HEIGHT_NUMBER, 480);
            let raw = if ok {
                SDL_CreateWindowWithProperties(props)
            } else {
                ptr::null_mut()
            };
            SDL_DestroyProperties(props);
            ensure!(
                !raw.is_null(),
                "SDL custom Wayland window: {}",
                sdl3::get_error()
            );
            let canvas = crate::renderer(Window::from_ll(video, raw, ptr::null_mut()))?;
            let wprops = SDL_GetWindowProperties(canvas.window().raw());
            let display = SDL_GetPointerProperty(
                wprops,
                SDL_PROP_WINDOW_WAYLAND_DISPLAY_POINTER,
                ptr::null_mut(),
            );
            let surf = SDL_GetPointerProperty(
                wprops,
                SDL_PROP_WINDOW_WAYLAND_SURFACE_POINTER,
                ptr::null_mut(),
            );
            ensure!(
                !display.is_null() && !surf.is_null(),
                "SDL did not export its Wayland handles"
            );
            // Neither the foreign display nor this proxy is owned by this connection.
            let conn = Connection::from_backend(Backend::from_foreign_display(display.cast()));
            let id = ObjectId::from_ptr(WlSurface::interface(), surf.cast())?;
            let surface = WlSurface::from_id(&conn, id)?;
            (canvas, conn, surface)
        };
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let mut state = State::default();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ())?;
        let shell: ZwlrLayerShellV1 = globals
            .bind(&qh, 1..=4, ())
            .context("niri must support wlr-layer-shell")?;
        if output.is_some() && shell.version() >= 2 {
            // Keep output proxies alive on this display. They identify which
            // monitor the foreign toplevel actually covers.
            for global in globals.contents().clone_list() {
                if global.interface == "wl_output" && global.version >= 4 {
                    let _: WlOutput = globals.registry().bind(global.name, 4, &qh, ());
                }
            }
            let _ = globals.bind::<ZwlrForeignToplevelManagerV1, _, _>(&qh, 2..=3, ());
        }
        // Passing no output lets niri select its currently active monitor.
        let role =
            shell.get_layer_surface(&surface, None, Role::Overlay, "niriplay".into(), &qh, ());
        role.set_anchor(Anchor::Top | Anchor::Right | Anchor::Bottom | Anchor::Left);
        role.set_size(0, 0);
        role.set_exclusive_zone(-1);
        role.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        surface.commit();
        queue.roundtrip(&mut state)?;
        if state.closed {
            bail!("niri closed the launcher overlay during setup");
        }
        let (w, h) = state
            .size
            .take()
            .context("niri did not configure the fullscreen overlay")?;
        canvas
            .window_mut()
            .set_size(w, h)
            .map_err(|e| anyhow!("setting initial overlay size: {e}"))?;
        let window = canvas.window().clone();
        Ok((
            canvas,
            Self {
                conn,
                queue,
                state,
                compositor,
                surface,
                role,
                output,
                _window: window,
            },
        ))
    }

    pub fn sync(&mut self, window: &mut Window) -> Result<bool> {
        self.queue.dispatch_pending(&mut self.state)?;
        if let Some((w, h)) = self.state.size.take() {
            window
                .set_size(w, h)
                .map_err(|e| anyhow!("resizing overlay: {e}"))?;
        }
        Ok(!self.state.closed)
    }

    pub fn behind_game(&self, matched: &mut Option<ObjectId>, game: &niri::Running) -> bool {
        self.output.as_ref().is_some_and(|output| {
            self.state.toplevels.fullscreen_on(
                matched,
                output,
                game.app_id.as_deref(),
                game.title.as_deref(),
            )
        })
    }

    // The next SDL present commits the layer change and its new frame together.
    pub fn position(&self, behind_fullscreen: bool) {
        if self.role.version() >= 2 {
            self.role.set_layer(if behind_fullscreen {
                Role::Top
            } else {
                Role::Overlay
            });
        }
    }

    pub fn resume_input(&self) {
        self.position(false);
        self.role
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        self.surface.set_input_region(None);
    }

    pub fn release_input(&self) {
        self.role
            .set_keyboard_interactivity(KeyboardInteractivity::None);
        let empty = self.compositor.create_region(&self.queue.handle(), ());
        self.surface.set_input_region(Some(&empty));
        empty.destroy();
        self.surface.commit();
        let _ = self.conn.flush();
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        self.role.destroy();
        let _ = self.conn.flush();
    }
}
