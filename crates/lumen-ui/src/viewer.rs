use std::time::{Duration, Instant};

use flume::Sender;
use gpui::{
    App, Bounds, BoxShadow, Context, CursorStyle, Decorations, FocusHandle, Focusable,
    HitboxBehavior, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    ResizeEdge, ScrollDelta, ScrollEvent, Size, StatefulInteractiveElement, Styled, Window,
    canvas, div, point, prelude::FluentBuilder, px, rgba, transparent_black,
};
use lumen_core::{
    FolderEntry, ImageFormat, ImageKey, TransformState, TrashReceipt, ViewportCamera,
};

use crate::atlas::{AtlasEntry, AtlasSlotKey, GpuAtlasRegistry, frame_to_render_image};
use crate::protocol::{BackendEvent, UiCommand};
use crate::theme::{LumenTheme, ThemeKind};
use crate::viewport::paint_active_image;

const HUD_AUTO_HIDE_AFTER: Duration = Duration::from_millis(2600);
const TOAST_AUTO_HIDE_AFTER: Duration = Duration::from_secs(5);
const CSD_SHADOW_INSET_PX: f32 = 10.0;
const CSD_CORNER_RADIUS_PX: f32 = 12.0;

pub type FirstFrameCallback = Box<dyn FnOnce(&mut Window, &mut App) + 'static>;

#[derive(Clone)]
struct ToastState {
    message: String,
    undo_receipt: Option<TrashReceipt>,
    is_error: bool,
    shown_at: Instant,
}

#[derive(Clone)]
struct ActiveDisplay {
    native_size: (u32, u32),
    format: ImageFormat,
    has_alpha: bool,
    transform: TransformState,
    atlas_entry: AtlasEntry,
}

/// Pure GPUI `0.3` image viewer view with frameless CSD, 4 original themes,
/// 120 Hz cursor-centered zoom/pan, instant arrow-key scrubbing, and Trash Undo toast.
pub struct LumenViewer {
    focus_handle: FocusHandle,
    cmd_tx: Sender<UiCommand>,
    theme_kind: ThemeKind,
    entries: Vec<FolderEntry>,
    active_index: Option<usize>,
    active_key: Option<ImageKey>,
    nav_gen: u64,
    camera: ViewportCamera,
    atlas: GpuAtlasRegistry,
    active_display: Option<ActiveDisplay>,
    decode_error: Option<String>,
    last_viewport_logical: (f32, f32),
    last_scale_factor: f32,
    last_requested_tier1: (u32, u32),
    dragging_pan: bool,
    last_drag_pos: Point<Pixels>,
    hud_visible: bool,
    hud_hovered: bool,
    hud_deadline_gen: u64,
    toast: Option<ToastState>,
    toast_gen: u64,
    first_frame_reported: bool,
    on_first_frame: Option<FirstFrameCallback>,
}

impl LumenViewer {
    pub fn new(
        cmd_tx: Sender<UiCommand>,
        initial_theme: ThemeKind,
        on_first_frame: Option<FirstFrameCallback>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            cmd_tx,
            theme_kind: initial_theme,
            entries: Vec::new(),
            active_index: None,
            active_key: None,
            nav_gen: 1,
            camera: ViewportCamera::default(),
            atlas: GpuAtlasRegistry::default(),
            active_display: None,
            decode_error: None,
            last_viewport_logical: (1280.0, 800.0),
            last_scale_factor: 1.0,
            last_requested_tier1: (0, 0),
            dragging_pan: false,
            last_drag_pos: point(px(0.0), px(0.0)),
            hud_visible: true,
            hud_hovered: false,
            hud_deadline_gen: 0,
            toast: None,
            toast_gen: 0,
            first_frame_reported: false,
            on_first_frame,
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    pub fn handle_backend_event(
        &mut self,
        event: BackendEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            BackendEvent::FolderLoaded {
                entries,
                active_index,
            }
            | BackendEvent::FolderUpdated {
                entries,
                active_index,
            } => {
                self.entries = entries;
                self.active_index = active_index;
                if let Some(idx) = active_index
                    && let Some(entry) = self.entries.get(idx)
                {
                    let new_key = entry.image_key();
                    if self.active_key.as_ref() != Some(&new_key) {
                        self.active_key = Some(new_key);
                    }
                }
                cx.notify();
            }
            BackendEvent::FrameReady {
                key,
                nav_gen,
                frame,
                native_size,
                format,
                has_alpha,
                transform,
            } => {
                if nav_gen < self.nav_gen {
                    return;
                }
                self.nav_gen = self.nav_gen.max(nav_gen);
                let Some(render_image) = frame_to_render_image(&frame) else {
                    return;
                };
                let slot = AtlasSlotKey {
                    key: key.clone(),
                    transform,
                };
                let entry = AtlasEntry {
                    image: render_image,
                    frame_width: frame.width,
                    frame_height: frame.height,
                    native_size,
                    format,
                    has_alpha,
                    byte_len: frame.byte_len(),
                    last_used: 0,
                };
                self.atlas.insert(slot, entry.clone(), true);
                self.active_key = Some(key.clone());
                self.decode_error = None;
                self.active_display = Some(ActiveDisplay {
                    native_size,
                    format,
                    has_alpha,
                    transform,
                    atlas_entry: entry,
                });
                self.last_requested_tier1 = (frame.width, frame.height);
                self.update_window_title(window);
                cx.notify();
            }
            BackendEvent::NeighborWarmed {
                key,
                frame,
                native_size,
                format,
                has_alpha,
                transform,
            } => {
                let Some(render_image) = frame_to_render_image(&frame) else {
                    return;
                };
                let slot = AtlasSlotKey { key, transform };
                let entry = AtlasEntry {
                    image: render_image,
                    frame_width: frame.width,
                    frame_height: frame.height,
                    native_size,
                    format,
                    has_alpha,
                    byte_len: frame.byte_len(),
                    last_used: 0,
                };
                self.atlas.insert(slot, entry, false);
            }
            BackendEvent::DecodeFailed {
                key,
                nav_gen,
                message,
            } => {
                if nav_gen < self.nav_gen {
                    return;
                }
                self.active_key = Some(key);
                self.active_display = None;
                self.decode_error = Some(message);
                cx.notify();
            }
            BackendEvent::Trashed { receipt, filename } => {
                self.atlas.remove_path(&receipt.original_path);
                self.show_toast(
                    format!("Moved \"{filename}\" to Trash"),
                    Some(receipt),
                    false,
                    window,
                    cx,
                );
            }
            BackendEvent::Restored { path } => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.show_toast(format!("Restored \"{name}\""), None, false, window, cx);
            }
            BackendEvent::ToastError(msg) => {
                self.show_toast(msg, None, true, window, cx);
            }
        }
    }

    fn update_window_title(&self, window: &mut Window) {
        let title = if let Some(name) = self.current_file_name() {
            format!("{name} — Lumen")
        } else {
            "Lumen".to_string()
        };
        window.set_window_title(&title);
    }

    fn current_file_name(&self) -> Option<&str> {
        self.active_index
            .and_then(|i| self.entries.get(i))
            .map(|e| e.file_name.as_str())
            .or_else(|| {
                self.active_key
                    .as_ref()
                    .and_then(|k| k.path.file_name())
                    .and_then(|n| n.to_str())
            })
    }

    fn current_viewport_device_px(&self) -> (u32, u32) {
        let s = self.last_scale_factor.max(0.5);
        (
            (self.last_viewport_logical.0 * s).ceil().max(64.0) as u32,
            (self.last_viewport_logical.1 * s).ceil().max(64.0) as u32,
        )
    }

    fn navigate_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let target = index.min(self.entries.len() - 1);
        if self.active_index == Some(target) && self.active_display.is_some() {
            return;
        }

        self.nav_gen += 1;
        let nav_gen = self.nav_gen;
        self.active_index = Some(target);
        let entry = &self.entries[target];
        let key = entry.image_key();
        self.active_key = Some(key.clone());
        self.decode_error = None;
        self.camera.reset_for_new_image();

        // Instant <1-frame swap when the neighbor frame is already resident in the GPU atlas.
        if let Some(warmed) = self
            .atlas
            .get_for_key_and_transform(&key, self.camera.transform)
        {
            self.atlas.pin(Some(AtlasSlotKey {
                key: key.clone(),
                transform: self.camera.transform,
            }));
            self.active_display = Some(ActiveDisplay {
                native_size: warmed.native_size,
                format: warmed.format,
                has_alpha: warmed.has_alpha,
                transform: self.camera.transform,
                atlas_entry: warmed,
            });
        }

        let _ = self.cmd_tx.send(UiCommand::Navigate {
            index: target,
            nav_gen,
            viewport_px: self.current_viewport_device_px(),
            transform: self.camera.transform,
        });
        self.update_window_title(window);
        cx.notify();
    }

    fn navigate_delta(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.entries.is_empty() {
            return;
        }
        let current = self.active_index.unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, self.entries.len() as isize - 1) as usize;
        self.navigate_to(next, window, cx);
    }

    fn request_transformed_frame(&mut self, high_quality: bool) {
        let Some(key) = self.active_key.clone() else {
            return;
        };
        let Some(display) = &self.active_display else {
            return;
        };
        let desired = self.camera.desired_tier1_device_size(
            self.last_viewport_logical,
            self.last_scale_factor,
            display.native_size,
        );
        self.last_requested_tier1 = desired;
        let _ = self.cmd_tx.send(UiCommand::RequestViewportFrame {
            key,
            nav_gen: self.nav_gen,
            viewport_px: desired,
            transform: self.camera.transform,
            high_quality,
        });
    }

    fn maybe_request_higher_res_tier1(&mut self) {
        let Some(display) = &self.active_display else {
            return;
        };
        let desired = self.camera.desired_tier1_device_size(
            self.last_viewport_logical,
            self.last_scale_factor,
            display.native_size,
        );
        let cur_w = display.atlas_entry.frame_width;
        let cur_h = display.atlas_entry.frame_height;
        let needs_upgrade = (desired.0 > cur_w.saturating_mul(115) / 100
            || desired.1 > cur_h.saturating_mul(115) / 100)
            && desired != self.last_requested_tier1;
        let transform_mismatch = display.transform != self.camera.transform;
        if needs_upgrade || transform_mismatch {
            self.request_transformed_frame(true);
        }
    }

    fn wake_hud(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.hud_visible = true;
        self.hud_deadline_gen += 1;
        let expected_gen = self.hud_deadline_gen;
        cx.notify();

        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(HUD_AUTO_HIDE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.hud_deadline_gen == expected_gen && !this.hud_hovered {
                    this.hud_visible = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_toast(
        &mut self,
        message: String,
        undo_receipt: Option<TrashReceipt>,
        is_error: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toast_gen += 1;
        let expected_gen = self.toast_gen;
        self.toast = Some(ToastState {
            message,
            undo_receipt,
            is_error,
            shown_at: Instant::now(),
        });
        cx.notify();

        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(TOAST_AUTO_HIDE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.toast_gen == expected_gen {
                    this.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn trigger_trash(&mut self) {
        if let Some(key) = &self.active_key {
            let _ = self.cmd_tx.send(UiCommand::TrashCurrent {
                path: key.path.clone(),
            });
        }
    }

    fn trigger_undo_trash(&mut self) {
        if let Some(receipt) = self.toast.as_ref().and_then(|t| t.undo_receipt.clone()) {
            self.toast = None;
            let _ = self.cmd_tx.send(UiCommand::UndoTrash { receipt });
        }
    }

    fn cycle_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_kind = self.theme_kind.next();
        let _ = self.cmd_tx.send(UiCommand::ThemeChanged(self.theme_kind));
        cx.notify();
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;

        match (ctrl, shift, key) {
            (true, _, "w") => {
                window.remove_window();
            }
            (true, _, "z") => {
                self.trigger_undo_trash();
                cx.notify();
            }
            (_, _, "escape") => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    window.remove_window();
                }
            }
            (_, _, "right") => self.navigate_delta(1, window, cx),
            (_, _, "left") => self.navigate_delta(-1, window, cx),
            (_, _, "home") => self.navigate_to(0, window, cx),
            (_, _, "end") => {
                if !self.entries.is_empty() {
                    self.navigate_to(self.entries.len() - 1, window, cx);
                }
            }
            (_, _, "0") => {
                if let Some(d) = &self.active_display {
                    self.camera.fit_to_window(
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    cx.notify();
                }
            }
            (_, _, "1") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.set_zoom_100(
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.maybe_request_higher_res_tier1();
                    cx.notify();
                }
            }
            (_, _, "+") | (_, _, "=") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.zoom_around_cursor(
                        1.25,
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    self.maybe_request_higher_res_tier1();
                    cx.notify();
                }
            }
            (_, _, "-") => {
                if let Some(d) = &self.active_display {
                    let center = (
                        self.last_viewport_logical.0 * 0.5,
                        self.last_viewport_logical.1 * 0.5,
                    );
                    self.camera.zoom_around_cursor(
                        0.8,
                        center,
                        self.last_viewport_logical,
                        self.last_scale_factor,
                        d.native_size,
                    );
                    cx.notify();
                }
            }
            (_, _, "f") | (_, _, "f11") => {
                window.toggle_fullscreen();
                cx.notify();
            }
            (_, false, "r") => {
                self.camera.transform.rotate_cw();
                self.camera.pan_logical = (0.0, 0.0);
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, true, "r") => {
                self.camera.transform.rotate_ccw();
                self.camera.pan_logical = (0.0, 0.0);
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "h") => {
                self.camera.transform.toggle_flip_h();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "v") => {
                self.camera.transform.toggle_flip_v();
                self.request_transformed_frame(true);
                cx.notify();
            }
            (_, _, "t") => {
                self.cycle_theme(cx);
            }
            (_, _, "delete") => {
                self.trigger_trash();
            }
            _ => {}
        }
    }

    fn render_header_bar(&self, theme: LumenTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let filename = self.current_file_name().unwrap_or("Lumen").to_string();
        let meta_badge = match &self.active_display {
            Some(d) => {
                let (ew, eh) = self.camera.effective_image_size(d.native_size);
                let zoom_pct = self.camera.zoom_percent(
                    self.last_viewport_logical,
                    self.last_scale_factor,
                    d.native_size,
                );
                let counter = match self.active_index {
                    Some(i) if !self.entries.is_empty() => format!("{} / {}  ·  ", i + 1, self.entries.len()),
                    _ => String::new(),
                };
                format!("{counter}{}  ·  {ew} × {eh}  ·  {zoom_pct}%", d.format.display_name())
            }
            None => String::new(),
        };

        div()
            .id("lumen-header")
            .absolute()
            .top(px(10.0))
            .left(px(14.0))
            .right(px(14.0))
            .h(px(40.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .justify_between()
            .rounded(px(10.0))
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hovered = *hovered;
            }))
            .on_mouse_down(MouseButton::Left, |event, window, cx| {
                cx.stop_propagation();
                if event.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .on_click(|event, window, cx| {
                if event.is_right_click() {
                    cx.stop_propagation();
                    window.show_window_menu(event.position());
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary)
                            .child(filename),
                    )
                    .when(!meta_badge.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.text_muted)
                                .child(meta_badge),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(self.hud_pill_button(
                        "theme-btn",
                        self.theme_kind.label(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.cycle_theme(cx);
                        }),
                    ))
                    .child(self.window_control_button(
                        "win-min",
                        "−",
                        theme,
                        false,
                        |_, window, _| window.minimize_window(),
                    ))
                    .child(self.window_control_button(
                        "win-max",
                        "□",
                        theme,
                        false,
                        |_, window, _| window.zoom_window(),
                    ))
                    .child(self.window_control_button(
                        "win-close",
                        "×",
                        theme,
                        true,
                        |_, window, _| window.remove_window(),
                    )),
            )
    }

    fn render_bottom_hud(&self, theme: LumenTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let can_prev = self.active_index.is_some_and(|i| i > 0);
        let can_next = self
            .active_index
            .is_some_and(|i| i + 1 < self.entries.len());

        div()
            .id("lumen-bottom-hud")
            .absolute()
            .bottom(px(14.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .id("lumen-bottom-pill")
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(12.0))
                    .bg(theme.surface)
                    .border_1()
                    .border_color(theme.border)
                    .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                        this.hud_hovered = *hovered;
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.hud_icon_btn(
                        "nav-prev",
                        "←",
                        can_prev,
                        theme,
                        cx.listener(|this, _, window, cx| this.navigate_delta(-1, window, cx)),
                    ))
                    .child(self.hud_icon_btn(
                        "nav-next",
                        "→",
                        can_next,
                        theme,
                        cx.listener(|this, _, window, cx| this.navigate_delta(1, window, cx)),
                    ))
                    .child(self.hud_divider(theme))
                    .child(self.hud_icon_btn(
                        "zoom-out",
                        "−",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            if let Some(d) = &this.active_display {
                                let c = (
                                    this.last_viewport_logical.0 * 0.5,
                                    this.last_viewport_logical.1 * 0.5,
                                );
                                this.camera.zoom_around_cursor(
                                    0.8,
                                    c,
                                    this.last_viewport_logical,
                                    this.last_scale_factor,
                                    d.native_size,
                                );
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "zoom-fit",
                        "Fit",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            if let Some(d) = &this.active_display {
                                this.camera.fit_to_window(
                                    this.last_viewport_logical,
                                    this.last_scale_factor,
                                    d.native_size,
                                );
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.hud_pill_button(
                        "zoom-100",
                        "100%",
                        theme,
                        cx.listener(|this, _, _, cx| {
                            if let Some(d) = &this.active_display {
                                let c = (
                                    this.last_viewport_logical.0 * 0.5,
                                    this.last_viewport_logical.1 * 0.5,
                                );
                                this.camera.set_zoom_100(
                                    c,
                                    this.last_viewport_logical,
                                    this.last_scale_factor,
                                    d.native_size,
                                );
                                this.maybe_request_higher_res_tier1();
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.hud_icon_btn(
                        "zoom-in",
                        "+",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            if let Some(d) = &this.active_display {
                                let c = (
                                    this.last_viewport_logical.0 * 0.5,
                                    this.last_viewport_logical.1 * 0.5,
                                );
                                this.camera.zoom_around_cursor(
                                    1.25,
                                    c,
                                    this.last_viewport_logical,
                                    this.last_scale_factor,
                                    d.native_size,
                                );
                                this.maybe_request_higher_res_tier1();
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.hud_divider(theme))
                    .child(self.hud_icon_btn(
                        "rot-ccw",
                        "↺",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.camera.transform.rotate_ccw();
                            this.camera.pan_logical = (0.0, 0.0);
                            this.request_transformed_frame(true);
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_icon_btn(
                        "rot-cw",
                        "↻",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.camera.transform.rotate_cw();
                            this.camera.pan_logical = (0.0, 0.0);
                            this.request_transformed_frame(true);
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_icon_btn(
                        "flip-h",
                        "⇄",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.camera.transform.toggle_flip_h();
                            this.request_transformed_frame(true);
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_icon_btn(
                        "flip-v",
                        "⇅",
                        self.active_display.is_some(),
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.camera.transform.toggle_flip_v();
                            this.request_transformed_frame(true);
                            cx.notify();
                        }),
                    ))
                    .child(self.hud_divider(theme))
                    .child(self.hud_icon_btn(
                        "trash-btn",
                        "⌫",
                        self.active_key.is_some(),
                        theme,
                        cx.listener(|this, _, _, _| {
                            this.trigger_trash();
                        }),
                    )),
            )
    }

    fn render_toast(
        &self,
        toast: &ToastState,
        theme: LumenTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let _ = toast.shown_at;
        div()
            .id("lumen-toast")
            .absolute()
            .bottom(px(66.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(10.0))
                    .bg(theme.surface_solid)
                    .border_1()
                    .border_color(if toast.is_error {
                        theme.danger
                    } else {
                        theme.border
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.text_primary)
                            .child(toast.message.clone()),
                    )
                    .when(toast.undo_receipt.is_some(), |el| {
                        el.child(
                            div()
                                .id("toast-undo-btn")
                                .px(px(10.0))
                                .py(px(3.0))
                                .rounded(px(6.0))
                                .bg(theme.accent)
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.accent_text)
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.trigger_undo_trash();
                                    cx.notify();
                                }))
                                .child("Undo"),
                        )
                    }),
            )
    }

    fn hud_divider(&self, theme: LumenTheme) -> impl IntoElement {
        div().w(px(1.0)).h(px(18.0)).mx(px(4.0)).bg(theme.border)
    }

    fn hud_pill_button(
        &self,
        id: &'static str,
        label: &'static str,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .text_xs()
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(move |s| s.bg(theme.surface_hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(label)
    }

    fn hud_icon_btn(
        &self,
        id: &'static str,
        symbol: &'static str,
        enabled: bool,
        theme: LumenTheme,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .w(px(28.0))
            .h(px(26.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .text_sm()
            .text_color(if enabled {
                theme.text_primary
            } else {
                theme.text_muted
            })
            .when(enabled, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(theme.surface_hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(on_click)
            })
            .child(symbol)
    }

    fn window_control_button(
        &self,
        id: &'static str,
        symbol: &'static str,
        theme: LumenTheme,
        is_close: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let hover_bg = if is_close {
            theme.danger
        } else {
            theme.surface_hover
        };
        div()
            .id(id)
            .w(px(26.0))
            .h(px(26.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .text_sm()
            .text_color(theme.text_primary)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(on_click)
            .child(symbol)
    }
}

impl Focusable for LumenViewer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LumenViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme_kind.palette();
        let decorations = window.window_decorations();
        let is_maximized_or_fs = window.is_maximized() || window.is_fullscreen();
        let use_csd_frame = matches!(decorations, Decorations::Client { .. }) && !is_maximized_or_fs;

        let inset = if use_csd_frame {
            px(CSD_SHADOW_INSET_PX)
        } else {
            px(0.0)
        };
        let rounding = if use_csd_frame {
            px(CSD_CORNER_RADIUS_PX)
        } else {
            px(0.0)
        };
        window.set_client_inset(inset);

        // Flush any GPU sprite atlas drops queued by eviction.
        self.atlas.flush_drops(window);

        // Track viewport logical size and scale factor for exact HiDPI camera math.
        let win_size = window.viewport_size();
        let scale_factor = window.scale_factor();
        let inset_f = inset.as_f32();
        let content_w = (win_size.width.as_f32() - inset_f * 2.0).max(1.0);
        let content_h = (win_size.height.as_f32() - inset_f * 2.0).max(1.0);
        self.last_viewport_logical = (content_w, content_h);
        self.last_scale_factor = scale_factor;

        // Fire one-shot callback once the first real decoded frame paints (used by benchmark mode).
        if self.active_display.is_some()
            && !self.first_frame_reported
            && let Some(cb) = self.on_first_frame.take()
        {
            self.first_frame_reported = true;
            window.on_next_frame(move |window, cx| {
                cb(window, cx);
            });
        }

        let active_draw = self.active_display.as_ref().map(|d| {
            let rect = self
                .camera
                .image_rect_logical((content_w, content_h), scale_factor, d.native_size);
            (d.atlas_entry.image.clone(), rect, d.has_alpha)
        });

        let viewport_canvas = canvas(
            |bounds, _window, _cx| bounds,
            move |bounds, _, window, _cx| {
                if let Some((image, rect, has_alpha)) = active_draw {
                    paint_active_image(window, bounds, rect, image, has_alpha, &theme);
                }
            },
        )
        .size_full();

        let inner_content = div()
            .id("lumen-content")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme.canvas_bg)
            .rounded(rounding)
            .when(use_csd_frame, |el| {
                el.border_1()
                    .border_color(theme.border)
                    .shadow(vec![
                        BoxShadow::new(
                            px(0.0),
                            px(2.0),
                            Hsla {
                                h: 0.0,
                                s: 0.0,
                                l: 0.0,
                                a: 0.42,
                            },
                        )
                        .blur_radius(px(10.0)),
                    ])
            })
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                cx.stop_propagation();
                if this.dragging_pan {
                    let dx = event.position.x.as_f32() - this.last_drag_pos.x.as_f32();
                    let dy = event.position.y.as_f32() - this.last_drag_pos.y.as_f32();
                    this.last_drag_pos = event.position;
                    if let Some(d) = &this.active_display {
                        this.camera.pan_by(
                            dx,
                            dy,
                            this.last_viewport_logical,
                            this.last_scale_factor,
                            d.native_size,
                        );
                        cx.notify();
                    }
                } else {
                    this.wake_hud(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus_handle, cx);
                    if event.click_count == 2 {
                        if let Some(d) = &this.active_display {
                            let local_cursor = (
                                event.position.x.as_f32() - inset_f,
                                event.position.y.as_f32() - inset_f,
                            );
                            this.camera.toggle_fit_100(
                                local_cursor,
                                this.last_viewport_logical,
                                this.last_scale_factor,
                                d.native_size,
                            );
                            this.maybe_request_higher_res_tier1();
                            cx.notify();
                        }
                    } else if !this.camera.fit_mode {
                        this.dragging_pan = true;
                        this.last_drag_pos = event.position;
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    this.dragging_pan = false;
                }),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let Some(d) = &this.active_display else {
                    return;
                };
                let dy = match event.delta {
                    ScrollDelta::Lines(p) => p.y,
                    ScrollDelta::Pixels(p) => p.y.as_f32() / 36.0,
                };
                if dy.abs() < 1e-4 {
                    return;
                }
                let factor = (1.15_f32).powf(dy.clamp(-4.0, 4.0));
                let local_cursor = (
                    event.position.x.as_f32() - inset_f,
                    event.position.y.as_f32() - inset_f,
                );
                this.camera.zoom_around_cursor(
                    factor,
                    local_cursor,
                    this.last_viewport_logical,
                    this.last_scale_factor,
                    d.native_size,
                );
                this.maybe_request_higher_res_tier1();
                cx.notify();
            }))
            .child(viewport_canvas)
            .when(self.active_display.is_none() && self.decode_error.is_none(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child("Lumen"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.text_muted)
                                .child("Open an image file or pass a path on the command line"),
                        ),
                )
            })
            .when_some(self.decode_error.clone(), |el, err| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_base()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.danger)
                                .child("Unable to display image"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_muted)
                                .child(err),
                        ),
                )
            })
            .when(self.hud_visible, |el| {
                el.child(self.render_header_bar(theme, cx))
                    .child(self.render_bottom_hud(theme, cx))
            })
            .when_some(self.toast.clone(), |el, toast| {
                el.child(self.render_toast(&toast, theme, cx))
            });

        div()
            .id("lumen-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .bg(if use_csd_frame {
                transparent_black()
            } else {
                theme.canvas_bg.into()
            })
            .when(use_csd_frame, |el| {
                let shadow_px = px(CSD_SHADOW_INSET_PX);
                el.p(shadow_px)
                    .child(
                        canvas(
                            |_bounds, window, _cx| {
                                window.insert_hitbox(
                                    Bounds::new(
                                        point(px(0.0), px(0.0)),
                                        window.window_bounds().get_bounds().size,
                                    ),
                                    HitboxBehavior::Normal,
                                )
                            },
                            move |_bounds, hitbox, window, _cx| {
                                let mouse = window.mouse_position();
                                let win = window.window_bounds().get_bounds().size;
                                if let Some(edge) = csd_resize_edge(mouse, shadow_px, win) {
                                    window.set_cursor_style(
                                        match edge {
                                            ResizeEdge::Top | ResizeEdge::Bottom => {
                                                CursorStyle::ResizeUpDown
                                            }
                                            ResizeEdge::Left | ResizeEdge::Right => {
                                                CursorStyle::ResizeLeftRight
                                            }
                                            ResizeEdge::TopLeft | ResizeEdge::BottomRight => {
                                                CursorStyle::ResizeUpLeftDownRight
                                            }
                                            ResizeEdge::TopRight | ResizeEdge::BottomLeft => {
                                                CursorStyle::ResizeUpRightDownLeft
                                            }
                                        },
                                        &hitbox,
                                    );
                                }
                            },
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .on_mouse_down(MouseButton::Left, move |e, window, _cx| {
                        let win = window.window_bounds().get_bounds().size;
                        if let Some(edge) = csd_resize_edge(e.position, shadow_px, win) {
                            window.start_window_resize(edge);
                        }
                    })
            })
            .child(inner_content)
            .when(!use_csd_frame && !is_maximized_or_fs, |el| {
                // Keep unused import `rgba` silent-free in case styling changes.
                let _ = rgba(0);
                el
            })
    }
}

fn csd_resize_edge(pos: Point<Pixels>, inset: Pixels, size: Size<Pixels>) -> Option<ResizeEdge> {
    let edge = if pos.y < inset && pos.x < inset {
        ResizeEdge::TopLeft
    } else if pos.y < inset && pos.x > size.width - inset {
        ResizeEdge::TopRight
    } else if pos.y < inset {
        ResizeEdge::Top
    } else if pos.y > size.height - inset && pos.x < inset {
        ResizeEdge::BottomLeft
    } else if pos.y > size.height - inset && pos.x > size.width - inset {
        ResizeEdge::BottomRight
    } else if pos.y > size.height - inset {
        ResizeEdge::Bottom
    } else if pos.x < inset {
        ResizeEdge::Left
    } else if pos.x > size.width - inset {
        ResizeEdge::Right
    } else {
        return None;
    };
    Some(edge)
}
