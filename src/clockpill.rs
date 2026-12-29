//! The time pill on a surface of its own, while it is placed apart from the apps bar.
use crate::place::{self, Align, Place};
use crate::{FIRST_STEP, Pill, draw, magnify};
use crate::autohide::AutoHide;
use crate::config::Key;
use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    seat::pointer::{BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind},
    shell::{
        WaylandSurface,
        wlr_layer::{KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::SlotPool,
};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection,
    protocol::{wl_output, wl_shm},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

pub struct ClockPill {
    pub layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    output: wl_output::WlOutput,
    /// Place, surface size and distance from the edge it was last set up with.
    at: (Place, (i32, i32), i32),
    pub scale: u32,
    pub configured: bool,
    pub auto_hide: AutoHide,
    pub hidden: bool,
    /// How far it has slid away, 0 to 1.
    pub slide: f32,
    frame_pending: bool,
    last_frame: Option<u32>,
    /// The pointer is on it.
    pub over: bool,
    /// The left button went down on it.
    pressed: bool,
}

impl ClockPill {
    pub fn place(&self) -> Place {
        self.at.0
    }

    pub fn width(&self) -> i32 {
        self.at.1.0
    }

    fn slide_target(&self) -> f32 {
        if self.hidden { 1.0 } else { 0.0 }
    }
}

impl Drop for ClockPill {
    fn drop(&mut self) {
        // Before the layer surface takes its surface with it.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
    }
}

impl Pill {
    /// The pills are one surface, or there is no time pill at all.
    pub(crate) fn joined(&self) -> bool {
        self.geo.lead > 0 || self.clock.width == 0.0
    }

    /// Where the time pill is: with the bar while joined.
    pub(crate) fn clock_place(&self) -> Place {
        if self.joined() { Place::bar(&self.config) } else { Place::clock(&self.config) }
    }

    /// The bar's sizes with room for the time pill, turned the time pill's way.
    pub(crate) fn clock_geo(&self) -> draw::Geometry {
        let place = self.clock_place();
        draw::Geometry { top: place.top, align: place.align, ..self.geo.leading(self.clock.width) }
    }

    /// Whether the time pill is slid away, on whichever surface shows it.
    pub(crate) fn clock_hidden(&self) -> bool {
        self.clockpill.as_ref().map_or(self.hidden, |c| c.hidden)
    }

    /// Make, move or drop the time pill's surface to match the placement.
    pub(crate) fn clock_sync(&mut self) {
        let Some(output) = self.entered.first().cloned().filter(|_| !self.joined()) else {
            self.clockpill = None;
            return;
        };
        let geo = self.clock_geo();
        let place = self.clock_place();
        let screen = self.screen().and_then(|i| i.logical_size).map_or(0, |s| s.0);
        let panel = crate::clock::capsule(&geo, geo.clock_width()).size;
        let width = if place.align == Align::Center { place::parity(panel.0, screen) } else { panel.0 };
        let at = (place, (width, panel.1), geo.gap);
        if let Some(clock) = self.clockpill.as_mut().filter(|c| c.output == output) {
            if clock.at == at {
                return;
            }
            let resized = clock.at.1 != at.1;
            clock.at = at;
            clock.layer.set_size(width as u32, panel.1 as u32);
            place::pin(&clock.layer, place, &geo);
            if resized {
                clock.configured = false;
                clock.layer.commit();
            }
            return;
        }
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some("smooth-linux-clock"), Some(&output));
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(width as u32, panel.1 as u32);
        place::pin(&layer, place, &geo);
        layer.commit();
        self.clockpill = match SlotPool::new((width * panel.1 * 4) as usize, &self.shm) {
            Ok(pool) => Some(ClockPill { layer, effect, pool, output, at, scale: self.scale, configured: false, auto_hide: AutoHide::default(), hidden: false, slide: 0.0, frame_pending: false, last_frame: None, over: false, pressed: false }),
            Err(e) => {
                eprintln!("smooth-linux: cannot show the clock: {e}");
                None
            }
        };
    }

    /// Decide whether it hides or shows. It is kept while the pointer, its menu, the panel or the
    /// overlay need it.
    pub(crate) fn clock_tick(&mut self, delay: Duration, now: Instant) {
        let keep = self.menu.as_ref().is_some_and(|m| m.clock) || self.panel.open() || self.organize.is_some();
        let auto = self.config.on(Key::ClockAutoHide);
        if let Some(clock) = &mut self.clockpill {
            clock.hidden = clock.auto_hide.update(auto, delay, keep || clock.over, now);
        }
    }

    /// Start sliding if it has to, unless a frame is already on its way.
    pub(crate) fn clock_animate(&mut self) {
        if self.clockpill.as_ref().is_some_and(|c| !c.frame_pending && c.slide != c.slide_target()) {
            self.clock_step(FIRST_STEP);
            self.clock_draw();
        }
    }

    fn clock_step(&mut self, dt: f32) {
        let animate = self.theme.animate;
        if let Some(clock) = &mut self.clockpill {
            let to = clock.slide_target();
            clock.slide = if animate { magnify::ease(clock.slide, to, dt) } else { to };
        }
    }

    pub(crate) fn clock_frame(&mut self, time: u32) {
        let Some(clock) = &mut self.clockpill else { return };
        clock.frame_pending = false;
        if clock.slide == clock.slide_target() {
            clock.last_frame = None;
            return;
        }
        let dt = clock.last_frame.map_or(FIRST_STEP, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        clock.last_frame = Some(time);
        self.clock_step(dt);
        self.clock_draw();
    }

    pub(crate) fn clock_draw(&mut self) {
        if let Err(e) = self.try_clock_draw() {
            eprintln!("smooth-linux: cannot draw the clock: {e}");
            self.clockpill = None;
        }
    }

    fn try_clock_draw(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let waiting = self.organize_hides();
        let lifted = self.panel.lifted();
        let blur = self.blurs() && !waiting;
        let look = self.look(blur);
        let geo = self.clock_geo();
        let auto = self.config.on(Key::ClockAutoHide);
        self.organize_stale();
        let Some(clock) = self.clockpill.as_mut().filter(|c| c.configured) else { return Ok(()) };
        let scale = clock.scale as i32;
        let (w, h) = (clock.at.1.0 * scale, clock.at.1.1 * scale);
        let offset = (clock.slide * (geo.travel() * scale) as f32).round() as i32;
        let gone = clock.slide >= 1.0;
        let (buffer, canvas) = clock.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        let canvas = &mut canvas[..(w * h * 4) as usize];
        canvas.fill(0);
        if !waiting && !lifted && !gone && let Some(face) = self.clock.face(geo, look, clock.scale) {
            let rows = geo.rows(offset, scale, h);
            let (stride, wide) = ((w * 4) as usize, face.width() as usize * 4);
            for y in rows.start.max(offset)..rows.end.min(h + offset) {
                let from = &face.data()[(y - offset) as usize * wide..][..wide];
                canvas[y as usize * stride..][..wide].copy_from_slice(from);
            }
        }

        let surface = clock.layer.wl_surface();
        let [x, y, cw, ch] = [geo.reach, geo.origin().1, geo.clock_width(), geo.height];
        let shape = if lifted { Vec::new() } else { draw::rounded_rows([x, y, cw, ch], geo.radius) };
        let hidden = auto && clock.hidden;
        let input = Region::new(&self.compositor)?;
        if hidden {
            let (top, height) = geo.strip(2);
            input.add(x, top, cw, height);
        } else {
            for &[x, y, w, h] in &shape {
                input.add(x, y, w, h);
            }
            if auto {
                // Up to the edge, or resting the pointer there would hide it again.
                let (top, height) = geo.strip(geo.gap.max(geo.radius));
                input.add(x, top, cw, height);
            }
        }
        surface.set_input_region(Some(input.wl_region()));
        if let Some(effect) = &clock.effect {
            let area = Region::new(&self.compositor)?;
            let down = offset / scale;
            for &[x, y, w, h] in &shape {
                let (top, bottom) = if offset == 0 { (y, y + h) } else { geo.clip(y + down, y + h + down) };
                if bottom > top && !gone {
                    area.add(x, top, w, bottom - top);
                }
            }
            effect.set_blur_region(blur.then(|| area.wl_region()));
        }
        surface.set_buffer_scale(scale);
        surface.damage_buffer(0, 0, w, h);
        if clock.slide != clock.slide_target() && !clock.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            clock.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        clock.layer.commit();
        Ok(())
    }

    pub(crate) fn clock_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let geo = self.clock_geo();
        let (x, y) = event.position;
        let (left, width, top, height) = (f64::from(geo.reach), f64::from(geo.clock_width()), f64::from(geo.origin().1), f64::from(geo.height));
        let on = (left..left + width).contains(&x) && (top..top + height).contains(&y);
        let Some(clock) = &mut self.clockpill else { return };
        clock.over = !matches!(event.kind, PointerEventKind::Leave { .. });
        match event.kind {
            PointerEventKind::Leave { .. } => {
                (clock.pressed, self.cursor) = (false, None);
                return;
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            PointerEventKind::Press { button, serial, .. } => {
                clock.pressed = on && button == BTN_LEFT;
                self.preview_dismiss();
                if self.menu.is_some() {
                    self.close_menu();
                } else if button == BTN_RIGHT {
                    self.open_menu(x, serial, None, true);
                }
            }
            PointerEventKind::Release { button: BTN_LEFT, .. } if clock.pressed && on => {
                clock.pressed = false;
                self.toggle_panel();
            }
            _ => {}
        }
        self.set_cursor(conn, if on { CursorIcon::Pointer } else { CursorIcon::Default });
    }
}
