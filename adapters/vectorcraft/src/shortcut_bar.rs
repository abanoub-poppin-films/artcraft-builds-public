//! POPPIN_ANDROID_SHORTCUT_BAR_V1 — the touch shortcut bar, the latched Ctrl / Shift / Alt keys and
//! the Shortcuts panel for VectorCraft on Android.
//!
//! Three pieces, all drawn by the adapter over the app's own UI:
//!
//! * two floating capsules, the way the design he approved draws them: an action capsule centred at
//!   the bottom (Undo, Redo, Save, Duplicate, Group/Ungroup, Fit to screen, More) and a modifier
//!   capsule above its left end holding the three keys, Ctrl / Shift / Alt. Delete (with its own
//!   confirm), the Shortcuts panel and the rest of the commands live in the overflow sheet, so the
//!   bar itself stays six actions wide;
//! * Ctrl / Shift / Alt keys that latch. One tap arms the key for the next tap on the canvas; a
//!   double tap locks it until it is tapped again. The armed keys reach the canvas through
//!   `FrameInput::latched`, the framework's own route for an app's latched modifiers, so a latched
//!   Ctrl reaches every tool as a real Ctrl+click (and not as a fake key press);
//! * a Shortcuts panel: a searchable list of every command the app has
//!   ([`shortcut_editor::entries`]), grouped by menu with Selection first, each row showing its key
//!   combination and running the command when tapped (`craft::ui::runtime::commands::fire`, the
//!   path a command-palette pick takes).
//!
//! The bar is painted rather than built from widgets, and its taps are taken out of `RawInput`
//! before egui sees them, the way `mobile_text_bar` does it: a tap on the bar must never also land
//! on the canvas underneath it. The panels are ordinary egui areas drawn above everything, so their
//! widgets take their own clicks.
//!
//! Colours and the label size come from the theme's resolved tokens
//! (`StyleCx::with_root(...).tokens`, the same set every craft widget reads), not from
//! `egui::Visuals`, so the bar is painted in the scheme's own surface, edge, ink and accent and
//! follows a scheme change with the rest of the app.
//!
//! Everything here is Android-shell only. No upstream crate is touched: the commands are the app's
//! own (`menus::invoke` runs a menu row; `fire` runs a catalogue command), and the latched keys and
//! the modal flag are fields the framework already offers on `FrameInput`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{
    pos2, vec2, Align2, Area, Color32, Context, CornerRadius, Event, FontId, Id, Order, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind,
};
use serde_json::json;

use craft::keymap::{CommandRef, Mods};
use craft::ui::runtime::commands::{FireSource, fire};
use craft::ui::style::{StyleCx, TypeRole};

use vectorcraft_ui_egui::{keymap, menus, shortcut_editor, VectorcraftApp};

/// Logged at startup, so a device log (and the packaged `.so` strings) can confirm this shell is the
/// one running.
pub const SHORTCUT_BAR_MARKER: &str = "POPPIN_ANDROID_SHORTCUT_BAR_V1";

/// The least touch target, in dp: the height of every capsule button and of every panel row.
const TOUCH_DP: f32 = 56.0;
/// Space between two buttons, and the padding inside a capsule.
const GAP: f32 = 4.0;
const PAD: f32 = 6.0;
/// How far the capsules stand from the screen's edges, in dp.
const INSET: f32 = 12.0;
/// How quickly a second tap on the same modifier locks it, in seconds.
const DOUBLE_TAP: f64 = 0.35;
/// The most rows the Shortcuts panel draws at once; the search narrows a longer list.
const MAX_ROWS: usize = 120;

// ---------------------------------------------------------------------------
// what the bar can be tapped for
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modifier {
    Ctrl,
    Shift,
    Alt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Undo,
    Redo,
    Save,
    Duplicate,
    GroupUngroup,
    Fit,
    Delete,
    Keys,
    More,
    Modifier(Modifier),
}

/// Work a tap queued, run on the next frame while the app can be borrowed mutably.
enum Cmd {
    /// A menu item, run exactly as its menu row runs it.
    Invoke(&'static str),
    /// Group when nothing grouped is selected, otherwise Ungroup.
    GroupUngroup,
    /// A command whose result names what it did (`{count, total}`), shown in the status line.
    InvokeReport(&'static str),
    /// A catalogue command, fired as a command-palette pick fires it.
    Fire(CommandRef),
}

// ---------------------------------------------------------------------------
// the latched modifier keys
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Latches {
    ctrl: bool,
    shift: bool,
    alt: bool,
    lock_ctrl: bool,
    lock_shift: bool,
    lock_alt: bool,
    tap_ctrl: Option<Instant>,
    tap_shift: Option<Instant>,
    tap_alt: Option<Instant>,
}

impl Latches {
    const NONE: Latches = Latches {
        ctrl: false,
        shift: false,
        alt: false,
        lock_ctrl: false,
        lock_shift: false,
        lock_alt: false,
        tap_ctrl: None,
        tap_shift: None,
        tap_alt: None,
    };

    /// Whether `modifier` is armed for the next tap on the canvas.
    fn armed(self, modifier: Modifier) -> bool {
        match modifier {
            Modifier::Ctrl => self.ctrl,
            Modifier::Shift => self.shift,
            Modifier::Alt => self.alt,
        }
    }

    /// Whether `modifier` stays armed until it is tapped again.
    fn locked(self, modifier: Modifier) -> bool {
        match modifier {
            Modifier::Ctrl => self.lock_ctrl,
            Modifier::Shift => self.lock_shift,
            Modifier::Alt => self.lock_alt,
        }
    }

    /// One tap on `modifier`: arm it for one use, lock it when it is the second tap in quick
    /// succession, and disarm it when it was locked.
    fn tap(&mut self, modifier: Modifier, now: Instant) {
        let (armed, locked, last) = match modifier {
            Modifier::Ctrl => (&mut self.ctrl, &mut self.lock_ctrl, &mut self.tap_ctrl),
            Modifier::Shift => (&mut self.shift, &mut self.lock_shift, &mut self.tap_shift),
            Modifier::Alt => (&mut self.alt, &mut self.lock_alt, &mut self.tap_alt),
        };
        let quick = last.is_some_and(|at| now.duration_since(at).as_secs_f64() < DOUBLE_TAP);
        if *locked {
            *locked = false;
            *armed = false;
        } else if quick {
            *locked = true;
            *armed = true;
        } else {
            *armed = !*armed;
        }
        *last = Some(now);
    }

    /// The modifiers to hand the framework this frame, releasing the ones that were armed for a
    /// single use once that use has happened.
    fn take_frame(&mut self, used: bool) -> Mods {
        let mods = Mods { cmd: self.ctrl, ctrl: self.ctrl, alt: self.alt, shift: self.shift };
        if used {
            if !self.lock_ctrl {
                self.ctrl = false;
            }
            if !self.lock_shift {
                self.shift = false;
            }
            if !self.lock_alt {
                self.alt = false;
            }
        }
        mods
    }
}

// ---------------------------------------------------------------------------
// state shared with the input and draw passes
// ---------------------------------------------------------------------------

/// The bar's buttons as drawn last frame, with the rect each one covers.
static BAR: Mutex<Vec<(Rect, Hit)>> = Mutex::new(Vec::new());
static ACTIVE_POINTER: Mutex<Option<Hit>> = Mutex::new(None);
static ACTIVE_TOUCH: Mutex<Option<(egui::TouchId, Hit)>> = Mutex::new(None);
static LATCHES: Mutex<Latches> = Mutex::new(Latches::NONE);
static PENDING: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());
static PANEL_OPEN: AtomicBool = AtomicBool::new(false);
static MORE_OPEN: AtomicBool = AtomicBool::new(false);
static CONFIRM_OPEN: AtomicBool = AtomicBool::new(false);
static QUERY: Mutex<String> = Mutex::new(String::new());
static FOCUS_SEARCH: AtomicBool = AtomicBool::new(false);
static ROWS: Mutex<Option<(String, Arc<Vec<Row>>)>> = Mutex::new(None);

/// The Shortcuts panel's search field, focused when the panel opens so the keyboard comes up.
const SEARCH_ID: &str = "poppin_shortcuts_search";

/// One row of the Shortcuts panel: a command the app has, its group and its key combination.
struct Row {
    group: String,
    label: String,
    chord: String,
    command: CommandRef,
}

// ---------------------------------------------------------------------------
// input: take the bar's taps out of RawInput before the canvas sees them
// ---------------------------------------------------------------------------

/// The layers the bar paints in. A press whose topmost layer is one of these is the bar's; anything
/// else is the app's, and the app keeps it.
const BAR_LAYERS: [&str; 5] = [
    "poppin_shortcut_bar",
    "poppin_shortcut_modifiers",
    "poppin_shortcut_more",
    "poppin_delete_confirm",
    "poppin_shortcuts",
];

/// Whether a widget that is not the bar's is the topmost thing at `pos`.
///
/// The capsules are painted over the app, so without this test a tap on a button underneath one
/// would be swallowed by the capsule and the app's button could not be reached at all. Where the app
/// has something, the capsule loses: the press is left in the stream and the app's own widget takes
/// it, which is the rule this needs until the app can reserve the space instead.
fn app_owns(ctx: &Context, pos: egui::Pos2) -> bool {
    match ctx.layer_id_at(pos) {
        Some(layer) => !BAR_LAYERS.iter().any(|name| layer.id == Id::unique(*name)),
        None => false,
    }
}

/// Logs every capsule button that lands on something the app drew: the guard for "no two interactive
/// rects intersect", so a regression shows in the device log instead of in his hands.
fn log_overlaps(ctx: &Context, hits: &[(Rect, Hit)]) {
    for (rect, hit) in hits {
        let points = [rect.center(), rect.left_center(), rect.right_center(), rect.center_top(), rect.center_bottom()];
        let under = points
            .iter()
            .find_map(|point| ctx.layer_id_at(*point).filter(|layer| !BAR_LAYERS.iter().any(|name| layer.id == Id::unique(*name))));
        if let Some(layer) = under {
            log::warn!("POPPIN bar overlap: {} at {rect:?} is over app layer {:?}; the app keeps the tap there", hit.name(), layer.id);
        }
    }
}

/// Intercepts touches and pointer presses on the bar, exactly as `mobile_text_bar` does: a tap on a
/// bar button is consumed, so the canvas underneath never sees it, and becomes a queued action. A
/// tap on a bar button that sits over one of the app's own widgets is left for the app.
pub fn process_raw_input(ctx: &Context, raw: &mut egui::RawInput) {
    if option_env!("ARTCRAFT_NO_BUTTONS").is_some() {
        return;
    }
    let hits: Vec<(Rect, Hit)> = {
        let bar = BAR.lock().unwrap_or_else(|error| error.into_inner());
        bar.clone()
    };
    if hits.is_empty() {
        return;
    }

    let mut tap: Option<Hit> = None;

    raw.events.retain(|event| match event {
        Event::Touch { id, phase, pos, .. } => {
            if *phase == egui::TouchPhase::Start {
                if let Some((_, hit)) = hits.iter().find(|(rect, _)| rect.contains(*pos)).filter(|_| !app_owns(ctx, *pos)) {
                    if let Ok(mut active) = ACTIVE_TOUCH.lock() {
                        *active = Some((*id, *hit));
                    }
                    return false;
                }
            }
            let mut active = ACTIVE_TOUCH.lock().unwrap_or_else(|error| error.into_inner());
            if let Some((touch, hit)) = *active {
                if touch == *id {
                    if *phase == egui::TouchPhase::End {
                        if hits.iter().any(|(rect, other)| *other == hit && rect.contains(*pos)) {
                            tap = Some(hit);
                        }
                        *active = None;
                    } else if *phase == egui::TouchPhase::Cancel {
                        *active = None;
                    }
                    return false;
                }
            }
            true
        }
        Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
            if *pressed {
                if let Some((_, hit)) = hits.iter().find(|(rect, _)| rect.contains(*pos)).filter(|_| !app_owns(ctx, *pos)) {
                    if let Ok(mut active) = ACTIVE_POINTER.lock() {
                        *active = Some(*hit);
                    }
                    return false;
                }
            } else {
                let mut active = ACTIVE_POINTER.lock().unwrap_or_else(|error| error.into_inner());
                if let Some(hit) = active.take() {
                    if hits.iter().any(|(rect, other)| *other == hit && rect.contains(*pos)) {
                        tap = Some(hit);
                    }
                    return false;
                }
            }
            true
        }
        Event::PointerMoved(_) => {
            let held = ACTIVE_POINTER.lock().map(|active| active.is_some()).unwrap_or(false);
            !held
        }
        _ => true,
    });

    if let Some(hit) = tap {
        on_tap(ctx, hit);
    }
}

impl Hit {
    /// The button's name, for the overlap guard's log line.
    fn name(self) -> &'static str {
        match self {
            Hit::Modifier(_) => "Modifier",
            Hit::Keys => "Keys",
            Hit::Delete => "Delete",
            Hit::More => "More",
            Hit::Undo => "Undo",
            Hit::Redo => "Redo",
            Hit::Save => "Save",
            Hit::Duplicate => "Dup",
            Hit::GroupUngroup => "Group",
            Hit::Fit => "Fit",
        }
    }
}

/// What one tap on the bar does.
fn on_tap(ctx: &Context, hit: Hit) {
    match hit {
        Hit::Modifier(modifier) => {
            let now = Instant::now();
            if let Ok(mut latches) = LATCHES.lock() {
                latches.tap(modifier, now);
            }
        }
        Hit::Undo => queue(Cmd::Invoke("edit.undo")),
        Hit::Redo => queue(Cmd::Invoke("edit.redo")),
        Hit::Save => queue(Cmd::Invoke("file.save")),
        Hit::Duplicate => queue(Cmd::Invoke("edit.duplicate")),
        Hit::GroupUngroup => queue(Cmd::GroupUngroup),
        Hit::Fit => queue(Cmd::Invoke("view.fitAll")),
        Hit::Delete => {
            MORE_OPEN.store(false, Ordering::Relaxed);
            CONFIRM_OPEN.store(true, Ordering::Relaxed);
        }
        Hit::Keys => {
            let open = !PANEL_OPEN.load(Ordering::Relaxed);
            PANEL_OPEN.store(open, Ordering::Relaxed);
            MORE_OPEN.store(false, Ordering::Relaxed);
            CONFIRM_OPEN.store(false, Ordering::Relaxed);
            if open {
                FOCUS_SEARCH.store(true, Ordering::Relaxed);
            }
        }
        Hit::More => {
            let open = !MORE_OPEN.load(Ordering::Relaxed);
            MORE_OPEN.store(open, Ordering::Relaxed);
            CONFIRM_OPEN.store(false, Ordering::Relaxed);
        }
    }
    ctx.request_repaint();
}

fn queue(cmd: Cmd) {
    if let Ok(mut pending) = PENDING.lock() {
        pending.push(cmd);
    }
}

// ---------------------------------------------------------------------------
// the latched keys, for the frame the canvas reads
// ---------------------------------------------------------------------------

/// The modifiers to latch onto this frame's pointer input, releasing the one-use ones as soon as a
/// press has used them. A press the bar itself took never reaches here: `process_raw_input` has
/// already consumed it.
pub fn latched_mods(raw: &egui::RawInput) -> Mods {
    let pressed = raw.events.iter().any(|event| {
        matches!(
            event,
            Event::PointerButton { pressed: true, .. } | Event::Touch { phase: egui::TouchPhase::Start, .. }
        )
    });
    let mut latches = LATCHES.lock().unwrap_or_else(|error| error.into_inner());
    latches.take_frame(pressed)
}

/// The window the app's own modal (the Shortcuts panel) is showing in, so the framework keeps the
/// app's other windows from taking input while it is open.
pub fn modal(ctx: &Context) -> Option<egui::ViewportId> {
    PANEL_OPEN.load(Ordering::Relaxed).then(|| ctx.viewport_id())
}

// ---------------------------------------------------------------------------
// running what a tap queued
// ---------------------------------------------------------------------------

/// Runs the commands the last frame's taps queued. Called at the start of the UI pass, where the app
/// can be borrowed mutably.
pub fn drain(app: &mut VectorcraftApp, ctx: &Context) {
    let pending: Vec<Cmd> = {
        let mut queued = PENDING.lock().unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut *queued)
    };
    for cmd in pending {
        match cmd {
            Cmd::Invoke(id) => menus::invoke(app, id, json!({})),
            Cmd::GroupUngroup => {
                // Ungroup only lights up when a group is selected, so it decides which of the two
                // this tap means: the same test the Object menu and the Properties panel make.
                let id = if menus::enabled(app, "object.ungroup") { "object.ungroup" } else { "object.group" };
                menus::invoke(app, id, json!({}));
            }
            Cmd::InvokeReport(id) => match app.run(id, json!({})) {
                // Select > Same > Clipping Mask Shape answers {count, total}: "12 of 14".
                Ok(value) => {
                    let count = value.get("count").and_then(|field| field.as_u64());
                    let total = value.get("total").and_then(|field| field.as_u64());
                    if let (Some(count), Some(total)) = (count, total) {
                        app.status(format!("{count} of {total}"));
                    }
                }
                Err(error) => app.status(error),
            },
            Cmd::Fire(command) => {
                let _ = fire(ctx, command, FireSource::Palette);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// drawing
// ---------------------------------------------------------------------------

/// The action capsule's buttons, left to right: `None` is the Group/Ungroup button, whose label
/// follows the selection.
const ACTIONS: [Option<(&str, Hit)>; 7] = [
    Some(("Undo", Hit::Undo)),
    Some(("Redo", Hit::Redo)),
    Some(("Save", Hit::Save)),
    Some(("Dup", Hit::Duplicate)),
    None,
    Some(("Fit", Hit::Fit)),
    Some(("More", Hit::More)),
];

/// The modifier capsule's keys, top to bottom.
const MODIFIERS: [(&str, Hit); 3] = [
    ("Ctrl", Hit::Modifier(Modifier::Ctrl)),
    ("Shift", Hit::Modifier(Modifier::Shift)),
    ("Alt", Hit::Modifier(Modifier::Alt)),
];

/// The bar's colours and label size, read once a frame from the theme's resolved tokens.
///
/// `StyleCx::with_root` is the framework's own way for code with a `Context` and no `Ui` to read the
/// root scope's tokens (the dock uses it for its sizes), so the bar paints in exactly the colours
/// the app's widgets paint in, in whichever scheme is active.
struct Palette {
    /// The capsule's fill and its edge.
    capsule: Color32,
    edge: Color32,
    /// A button at rest, armed (a modifier waiting for its tap) and locked (a modifier held down).
    rest: Color32,
    armed: Color32,
    locked: Color32,
    /// Ink at rest, on an armed or locked button, and for a button that cannot run.
    ink: Color32,
    ink_marked: Color32,
    ink_off: Color32,
    /// A hovered row in the overflow sheet.
    hover: Color32,
    /// Secondary and tertiary ink: a row's group caption, a command's key combination.
    ink_muted: Color32,
    ink_faint: Color32,
    /// Type sizes from the theme's roles: a row's label, its caption, the panel's title.
    label: FontId,
    caption: FontId,
    title: FontId,
    /// Corner radii in points: a button's and a sheet's.
    radius_button: f32,
    radius_sheet: f32,
}

impl Palette {
    fn of(ctx: &Context) -> Self {
        StyleCx::with_root(ctx, |cx| {
            let tokens = cx.tokens;
            let color = &tokens.color;
            Palette {
                capsule: cx.color(color.surface.panel).egui(),
                edge: cx.color(color.line.border).egui(),
                rest: cx.color(color.surface.control).egui(),
                armed: cx.color(color.state.selected).egui(),
                locked: cx.color(color.accent.solid).egui(),
                ink: cx.color(color.text.normal).egui(),
                ink_marked: cx.color(color.text.on_selected).egui(),
                ink_off: cx.color(color.text.disabled).egui(),
                hover: cx.color(color.state.hover).egui(),
                ink_muted: cx.color(color.text.muted).egui(),
                ink_faint: cx.color(color.text.faint).egui(),
                label: FontId::proportional(tokens.typography.get(TypeRole::Label).size),
                caption: FontId::proportional(tokens.typography.get(TypeRole::Caption).size),
                title: FontId::proportional(tokens.typography.get(TypeRole::Title).size),
                radius_button: tokens.shape.radius.button,
                radius_sheet: tokens.shape.radius.surface,
            }
        })
    }
}

/// Draws the capsules and whichever panel is open. Called after the app's own UI pass, every frame.
///
/// Colours, radii and type sizes come from the theme's resolved tokens (`Palette::of`), so the bar
/// is painted in the scheme's own panel, edge, ink and accent and follows a scheme change with the
/// rest of the app.
pub fn show(ctx: &Context, app: &VectorcraftApp) {
    if option_env!("ARTCRAFT_NO_BUTTONS").is_some() {
        return;
    }
    // The least touch target in points: the app's UI Scaling zooms egui, and a point is worth
    // `zoom` dp on the device.
    let dp = TOUCH_DP / ctx.zoom_factor().clamp(0.5, 2.0);
    let screen = ctx.content_rect();
    let (actions, shown) = bar_rect(screen, dp, ACTIONS.len());
    // Ctrl, Shift and Alt modify the canvas, so they are drawn only while a document is open: on
    // the start screen they would sit on top of the template list and mean nothing.
    let modifiers = (!app.session.documents().is_empty()).then(|| modifier_rect(screen, dp, actions, MODIFIERS.len()));
    let palette = Palette::of(ctx);

    show_actions(ctx, app, actions, dp, shown, &palette);
    if let Some(modifiers) = modifiers {
        show_modifiers(ctx, modifiers, dp, &palette);
    }
    if MORE_OPEN.load(Ordering::Relaxed) {
        show_more(ctx, app, actions, dp, &palette);
    }
    if CONFIRM_OPEN.load(Ordering::Relaxed) {
        show_confirm(ctx, actions, dp, &palette);
    }
    if PANEL_OPEN.load(Ordering::Relaxed) {
        show_panel(ctx, app, screen, dp, &palette);
    }
}

/// The least a cell may be: 44 dp of finger, in points.
fn least_cell(dp: f32) -> f32 {
    dp * (44.0 / TOUCH_DP)
}

/// The action capsule's rect and the number of cells that fit in it.
///
/// The pill is centred at the bottom of the screen and inset from its edges, and it never runs off
/// them: a narrow phone gives up cells to the overflow sheet before it gives up the 44-point
/// minimum, so the last cell is always More and nothing is clipped.
fn bar_rect(screen: Rect, dp: f32, count: usize) -> (Rect, usize) {
    let available = screen.width() - 2.0 * INSET;
    let least = least_cell(dp);
    let mut shown = count;
    let mut cell = dp;
    while shown > 1 {
        cell = (available - 2.0 * PAD - (shown - 1) as f32 * GAP) / shown as f32;
        if cell >= least {
            break;
        }
        shown -= 1;
    }
    cell = cell.max(least).min(dp);
    let width = shown as f32 * cell + (shown.saturating_sub(1)) as f32 * GAP + 2.0 * PAD;
    let height = cell + 2.0 * PAD;
    let left = (screen.center().x - width * 0.5).max(screen.left() + INSET);
    (Rect::from_min_size(pos2(left, screen.bottom() - INSET - height), vec2(width, height)), shown)
}

/// The modifier capsule's rect: one column of `count` keys standing above the action capsule's
/// left end, so Ctrl/Shift/Alt are one tap away without taking width from the actions.
fn modifier_rect(screen: Rect, dp: f32, actions: Rect, count: usize) -> Rect {
    let height = count as f32 * dp + (count.saturating_sub(1)) as f32 * GAP + 2.0 * PAD;
    let width = dp + 2.0 * PAD;
    Rect::from_min_size(pos2(screen.left() + INSET, actions.top() - height - GAP), vec2(width, height))
}

/// `count` evenly spaced cells across `row`, `padding` inside each end.
fn cells(row: Rect, count: usize, padding: f32) -> Vec<Rect> {
    let count = count.max(1);
    let usable = row.width() - 2.0 * padding - (count.saturating_sub(1)) as f32 * GAP;
    let width = (usable / count as f32).max(1.0);
    (0..count)
        .map(|index| {
            let x = row.left() + padding + index as f32 * (width + GAP);
            Rect::from_min_size(pos2(x, row.top() + padding), vec2(width, row.height() - 2.0 * padding))
        })
        .collect()
}

/// One column of cells down `column`, `padding` inside each end.
fn column(column: Rect, count: usize, padding: f32) -> Vec<Rect> {
    let count = count.max(1);
    let usable = column.height() - 2.0 * padding - (count.saturating_sub(1)) as f32 * GAP;
    let height = (usable / count as f32).max(1.0);
    (0..count)
        .map(|index| {
            let y = column.top() + padding + index as f32 * (height + GAP);
            Rect::from_min_size(pos2(column.left() + padding, y), vec2(column.width() - 2.0 * padding, height))
        })
        .collect()
}

/// A capsule's background: the theme's panel fill and border, rounded to a pill.
fn paint_capsule(ui: &egui::Ui, capsule: Rect, palette: &Palette) {
    let radius = (capsule.height() * 0.5).round().clamp(0.0, 255.0) as u8;
    ui.painter().rect(
        capsule,
        CornerRadius::same(radius),
        palette.capsule,
        Stroke::new(1.0, palette.edge),
        StrokeKind::Inside,
    );
}

fn show_actions(ctx: &Context, app: &VectorcraftApp, capsule: Rect, dp: f32, shown: usize, palette: &Palette) {
    let ungroup = menus::enabled(app, "object.ungroup");
    let group_label = if ungroup { "Ungroup" } else { "Group" };
    // The cells that fit, in order, with More last: it is the cell that reaches whatever was left
    // out, so it is the one that must never be dropped.
    let shown = shown.clamp(1, ACTIONS.len());
    let visible: Vec<&Option<(&str, Hit)>> = if shown == ACTIONS.len() {
        ACTIONS.iter().collect()
    } else {
        ACTIONS[..shown - 1].iter().chain(std::iter::once(&ACTIONS[ACTIONS.len() - 1])).collect()
    };
    let mut hits: Vec<(Rect, Hit)> = Vec::with_capacity(visible.len());

    Area::new(Id::unique("poppin_shortcut_bar"))
        .order(Order::Foreground)
        .interactable(false)
        .fixed_pos(capsule.min)
        .show(ctx, |ui| {
            ui.set_min_size(capsule.size());
            paint_capsule(ui, capsule, palette);
            let cells = cells(capsule, visible.len(), PAD);
            for (index, action) in visible.iter().enumerate() {
                let (label, hit, active) = match action {
                    None => (group_label, Hit::GroupUngroup, false),
                    Some((label, hit)) => {
                        let active = match hit {
                            Hit::More => MORE_OPEN.load(Ordering::Relaxed),
                            _ => false,
                        };
                        (*label, *hit, active)
                    }
                };
                let enabled = match hit {
                    Hit::Undo => menus::enabled(app, "edit.undo"),
                    Hit::Redo => menus::enabled(app, "edit.redo"),
                    Hit::Save => menus::enabled(app, "file.save"),
                    Hit::Duplicate => menus::enabled(app, "edit.duplicate"),
                    Hit::GroupUngroup => menus::enabled(app, "object.group") || ungroup,
                    Hit::Fit => menus::enabled(app, "view.fitAll"),
                    _ => true,
                };
                paint_button(ui, cells[index], label, active, enabled, false, dp, palette);
                hits.push((cells[index], hit));
            }
        });

    log_overlaps(ctx, &hits);
    if let Ok(mut drawn) = BAR.lock() {
        *drawn = hits;
    }
}

fn show_modifiers(ctx: &Context, capsule: Rect, dp: f32, palette: &Palette) {
    let latches = LATCHES.lock().map(|latches| *latches).unwrap_or(Latches::NONE);
    let mut hits: Vec<(Rect, Hit)> = Vec::with_capacity(MODIFIERS.len());

    Area::new(Id::unique("poppin_shortcut_modifiers"))
        .order(Order::Foreground)
        .interactable(false)
        .fixed_pos(capsule.min)
        .show(ctx, |ui| {
            ui.set_min_size(capsule.size());
            paint_capsule(ui, capsule, palette);
            let cells = column(capsule, MODIFIERS.len(), PAD);
            for (index, (label, hit)) in MODIFIERS.iter().enumerate() {
                if let Hit::Modifier(modifier) = hit {
                    let armed = latches.armed(*modifier);
                    let locked = latches.locked(*modifier);
                    paint_button(ui, cells[index], label, armed, true, locked, dp, palette);
                }
                hits.push((cells[index], *hit));
            }
        });

    if let Ok(mut drawn) = BAR.lock() {
        drawn.extend(hits);
    }
}

/// One bar button: a rounded fill from the theme, its label in the theme's label size, filled with
/// the accent while it is locked and washed with the accent while it is armed.
fn paint_button(ui: &egui::Ui, rect: Rect, label: &str, active: bool, enabled: bool, locked: bool, dp: f32, palette: &Palette) {
    let fill = if locked {
        palette.locked
    } else if active {
        palette.armed
    } else {
        palette.rest
    };
    let color = if !enabled {
        palette.ink_off
    } else if locked || active {
        palette.ink_marked
    } else {
        palette.ink
    };
    let radius = palette.radius_button.round().clamp(0.0, 255.0) as u8;
    ui.painter()
        .rect(rect, CornerRadius::same(radius), fill, Stroke::NONE, StrokeKind::Inside);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, palette.label.clone(), color);
    if locked {
        // A locked key stays armed: a filled dot in the corner says so without a second label.
        ui.painter()
            .circle_filled(pos2(rect.right() - dp * 0.16, rect.top() + dp * 0.16), dp * 0.06, color);
    }
}

/// The overflow menu: the actions that do not earn a place on the bar.
/// One row of the overflow sheet.
enum MoreRow {
    /// A command the app already has: its id, and whether the bar reports the command's own result.
    Run(&'static str, bool),
    /// The Shortcuts panel: not a command, a bar mode.
    Keys,
    /// Delete: asks in `show_confirm` before running `object.delete`.
    Delete,
    /// Nothing in this build runs it. Drawn dimmed.
    Disabled,
}

/// Every command the bar does not have room for, in one sheet above the action capsule.
fn show_more(ctx: &Context, app: &VectorcraftApp, actions: Rect, dp: f32, palette: &Palette) {
    // TODO(POPPIN): "Separate Colors" has no command in this build. The Recolor dialog has its own
    // "Separate colors into rows" button (`dialogs/recolor.rs`), but no command id runs it, so the
    // row is drawn dimmed and does nothing. It needs an engine or UI command before it can be wired.
    let items: [(&str, MoreRow); 9] = [
        ("Copy", MoreRow::Run("edit.copy", false)),
        ("Cut", MoreRow::Run("edit.cut", false)),
        ("Bring to Front", MoreRow::Run("object.arrange.bringToFront", false)),
        ("Send to Back", MoreRow::Run("object.arrange.sendToBack", false)),
        ("Convert to Shape", MoreRow::Run("object.shape.convertToShape", false)),
        // Select > Same > Clipping Mask Shape: every mask whose clipping path has the shape of the
        // selected one. Its result says how many of the document's masks it selected.
        ("Same Mask Shape", MoreRow::Run("select.same.clippingMaskShape", true)),
        // Select > Shortcuts... : the panel that lists every command, searchable, tap to run.
        ("Shortcuts", MoreRow::Keys),
        ("Delete", MoreRow::Delete),
        ("Separate Colors", MoreRow::Disabled),
    ];

    let height = items.len() as f32 * dp + 2.0 * PAD;
    let width = (actions.width() * 1.6).clamp(220.0, ctx.content_rect().width() - 2.0 * INSET);
    let origin = pos2(actions.right() - width, (actions.top() - height - GAP).max(ctx.content_rect().top()));
    let panel = Rect::from_min_size(origin, vec2(width, height));

    Area::new(Id::unique("poppin_shortcut_more"))
        .order(Order::Foreground)
        .fixed_pos(origin)
        .show(ctx, |ui| {
            ui.set_min_size(panel.size());
            ui.painter().rect(
                panel,
                CornerRadius::same(palette.radius_sheet.round().clamp(0.0, 255.0) as u8),
                palette.capsule,
                Stroke::new(1.0, palette.edge),
                StrokeKind::Inside,
            );
            for (index, (label, row)) in items.iter().enumerate() {
                let rect = Rect::from_min_size(
                    pos2(panel.left() + PAD, panel.top() + PAD + index as f32 * dp),
                    vec2(panel.width() - 2.0 * PAD, dp),
                );
                let enabled = match row {
                    MoreRow::Run(id, _) => menus::enabled(app, id),
                    MoreRow::Keys | MoreRow::Delete => true,
                    MoreRow::Disabled => false,
                };
                let response = ui.interact(rect, Id::unique("poppin_shortcut_more_row").with(index), Sense::click());
                let color = if enabled { palette.ink } else { palette.ink_off };
                if response.hovered() && enabled {
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(palette.radius_button.round().clamp(0.0, 255.0) as u8),
                        palette.hover,
                    );
                }
                ui.painter().text(
                    pos2(rect.left() + 8.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    *label,
                    palette.label.clone(),
                    color,
                );
                if response.clicked() && enabled {
                    match row {
                        MoreRow::Run(id, reports) => {
                            queue(if *reports { Cmd::InvokeReport(id) } else { Cmd::Invoke(id) });
                        }
                        MoreRow::Keys => PANEL_OPEN.store(true, Ordering::Relaxed),
                        MoreRow::Delete => CONFIRM_OPEN.store(true, Ordering::Relaxed),
                        MoreRow::Disabled => {}
                    }
                    MORE_OPEN.store(false, Ordering::Relaxed);
                }
            }
        });
}

/// Delete asks first: a two-button strip above the action capsule.
fn show_confirm(ctx: &Context, actions: Rect, dp: f32, palette: &Palette) {
    let width = (actions.width() * 1.2).clamp(220.0, 420.0);
    let height = dp + 2.0 * PAD;
    let origin = pos2(
        actions.center().x - width * 0.5,
        (actions.top() - height - GAP).max(ctx.content_rect().top()),
    );
    let panel = Rect::from_min_size(origin, vec2(width, height));

    Area::new(Id::unique("poppin_delete_confirm"))
        .order(Order::Foreground)
        .fixed_pos(origin)
        .show(ctx, |ui| {
            ui.set_min_size(panel.size());
            ui.painter().rect(
                panel,
                CornerRadius::same(palette.radius_sheet.round().clamp(0.0, 255.0) as u8),
                palette.capsule,
                Stroke::new(1.0, palette.edge),
                StrokeKind::Inside,
            );
            ui.add_space(PAD);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                let button = vec2((width - 3.0 * PAD) * 0.5, dp);
                if ui.add_sized(button, egui::Button::new("Cancel")).clicked() {
                    CONFIRM_OPEN.store(false, Ordering::Relaxed);
                }
                if ui.add_sized(button, egui::Button::new(RichText::new("Delete").strong())).clicked() {
                    CONFIRM_OPEN.store(false, Ordering::Relaxed);
                    queue(Cmd::Invoke("object.delete"));
                }
            });
        });
}

/// The Shortcuts panel: every command the app has, grouped by menu, with search, run on tap.
fn show_panel(ctx: &Context, app: &VectorcraftApp, screen: Rect, dp: f32, palette: &Palette) {
    let width = (screen.width() - 2.0 * PAD).min(560.0);
    let height = (screen.height() * 0.82).max(240.0).min((screen.height() - 2.0 * PAD).max(240.0));
    let origin = pos2(screen.center().x - width * 0.5, screen.top() + PAD);
    let panel = Rect::from_min_size(origin, vec2(width, height));

    Area::new(Id::unique("poppin_shortcuts"))
        .order(Order::Foreground)
        .fixed_pos(origin)
        .show(ctx, |ui| {
            ui.set_min_size(panel.size());
            ui.painter().rect(
                panel,
                CornerRadius::same(palette.radius_sheet.round().clamp(0.0, 255.0) as u8),
                palette.capsule,
                Stroke::new(1.0, palette.edge),
                StrokeKind::Inside,
            );
            ui.add_space(PAD);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.vertical(|ui| {
                    ui.set_width(panel.width() - 2.0 * PAD);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Shortcuts").font(palette.title.clone()).color(palette.ink));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add_sized(vec2(dp * 1.3, dp * 0.7), egui::Button::new("Close")).clicked() {
                                PANEL_OPEN.store(false, Ordering::Relaxed);
                            }
                        });
                    });

                    let mut query = QUERY.lock().map(|query| query.clone()).unwrap_or_default();
                    let search = ui.add_sized(
                        vec2(ui.available_width(), dp * 0.8),
                        egui::TextEdit::singleline(&mut query).id(Id::unique(SEARCH_ID)).hint_text("Search commands"),
                    );
                    if FOCUS_SEARCH.swap(false, Ordering::Relaxed) {
                        search.request_focus();
                    }
                    if search.changed() {
                        if let Ok(mut stored) = QUERY.lock() {
                            *stored = query.clone();
                        }
                    }

                    let rows = rows_for(app, &query);
                    let list_height = (height - 3.6 * dp).max(dp);
                    let shown = rows.len().min(MAX_ROWS);
                    let mut run: Option<CommandRef> = None;
                    ScrollArea::vertical()
                        .id_salt("poppin_shortcuts_rows")
                        .max_height(list_height)
                        .show(ui, |ui| {
                        for index in 0..shown {
                            let row = &rows[index];
                            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), dp), Sense::click());
                            if response.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(palette.radius_button.round().clamp(0.0, 255.0) as u8),
                                    palette.hover,
                                );
                            }
                            ui.painter().text(
                                pos2(rect.left() + 8.0, rect.center().y - dp * 0.16),
                                Align2::LEFT_CENTER,
                                &row.group,
                                palette.caption.clone(),
                                palette.ink_muted,
                            );
                            ui.painter().text(
                                pos2(rect.left() + 8.0, rect.center().y + dp * 0.18),
                                Align2::LEFT_CENTER,
                                &row.label,
                                palette.label.clone(),
                                palette.ink,
                            );
                            if !row.chord.is_empty() {
                                ui.painter().text(
                                    pos2(rect.right() - 8.0, rect.center().y),
                                    Align2::RIGHT_CENTER,
                                    &row.chord,
                                    palette.caption.clone(),
                                    palette.ink_faint,
                                );
                            }
                            if response.clicked() {
                                run = Some(row.command.clone());
                            }
                        }
                        if rows.len() > shown {
                            ui.label(
                                RichText::new(format!("{} more: type to narrow the list", rows.len() - shown))
                                    .font(palette.caption.clone())
                                    .color(palette.ink_faint),
                            );
                        }
                    });
                    if let Some(command) = run {
                        queue(Cmd::Fire(command));
                        PANEL_OPEN.store(false, Ordering::Relaxed);
                    }
                });
            });
        });
}

// ---------------------------------------------------------------------------
// the catalogue behind the panel
// ---------------------------------------------------------------------------

/// Every command the app has, filtered by `query` and ordered with Selection first, the menus next
/// and Tools last. Rebuilt only when the query changes: the catalogue is the app's own.
fn rows_for(app: &VectorcraftApp, query: &str) -> Arc<Vec<Row>> {
    let mut cache = ROWS.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((cached, rows)) = cache.as_ref() {
        if cached.as_str() == query {
            return Arc::clone(rows);
        }
    }
    let platform = keymap::platform();
    let needle = query.trim().to_lowercase();
    let mut rows: Vec<Row> = Vec::new();
    for entry in shortcut_editor::entries().iter() {
        if !needle.is_empty() {
            let haystack = format!("{} {}", entry.label.to_lowercase(), entry.group.to_lowercase());
            if !haystack.contains(&needle) {
                continue;
            }
        }
        let chord = menus::shortcut_of(app, &entry.key).map(|chord| chord.display(platform)).unwrap_or_default();
        rows.push(Row {
            group: entry.group.clone(),
            label: entry.label.clone(),
            chord,
            command: keymap::command_of(&entry.key),
        });
    }
    rows.sort_by(|a, b| rank(&a.group).cmp(&rank(&b.group)).then_with(|| a.group.cmp(&b.group)));
    let rows = Arc::new(rows);
    *cache = Some((query.to_string(), Arc::clone(&rows)));
    rows
}

/// Selection first, then the menus, with Tools last.
fn rank(group: &str) -> u8 {
    if group.starts_with("Select") {
        0
    } else if group == "Tools" {
        2
    } else {
        1
    }
}
