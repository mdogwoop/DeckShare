//! Gamescope / XWayland touchscreen & pointer input normalizer for Slint (`winit` 0.30).
//!
//! Fixes four concrete failure modes observed in Steam Deck Gaming Mode (Gamescope + XWayland):
//! 1. **Slint `TouchState` permanent deadlock**: `i-slint-core`'s multi-touch recognizer keeps
//!    touch IDs in `active_touches` forever if XWayland/Gamescope drops `XI_TouchEnd` or sends
//!    `XI_TouchCancel` (unhandled by `winit` X11). After 2 leaked touches (`len >= 3`), all
//!    subsequent touches are permanently ignored. We bypass `TouchState` completely and handle
//!    single-touch pointer synthesis with automatic stale-touch recovery.
//! 2. **`CursorLeft` cancels active touch**: `i-slint-backend-winit` only sets `self.pressed` on
//!    `MouseInput`, not `Touch`, so Gamescope cursor auto-hide (`CursorLeft`) during a tap sends
//!    `MouseEvent::Exit` and drops `TouchArea.clicked`. We suppress `CursorLeft` while a touch or
//!    mouse button is active.
//! 3. **Stuck `TouchArea` grab**: If a `MouseInput(Released)` or `Touch(Ended)` is dropped (e.g.
//!    when Steam Overlay/QAM steals focus), `handle_mouse_grab` routes future presses to the old
//!    grabber instead of hit-testing the new button. We explicitly release stale grabs on focus
//!    loss or when a new press arrives while an earlier press is still open.
//! 4. **Touch + emulated `MouseInput` duplication & tap-slop drift**: We deduplicate emulated
//!    mouse clicks arriving within 80 ms of a touch event, and stabilize short taps (<= 18 logical
//!    px movement) so slight finger roll on compact 36px touchscreen buttons still fires `clicked`.

use slint::{
    ComponentHandle, LogicalPosition,
    platform::{PointerEventButton, WindowEvent as SlintWindowEvent},
    winit_030::{
        EventResult, WinitWindowAccessor,
        winit::event::{ElementState, MouseButton, TouchPhase, WindowEvent as WinitWindowEvent},
    },
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const TOUCH_MOUSE_DEDUP_WINDOW: Duration = Duration::from_millis(80);
const TAP_SLOP_LOGICAL_PX: f32 = 18.0;
const GAMESCOPE_MOUSE_TAP_MAX_DURATION: Duration = Duration::from_millis(500);
const DEBUG_LOG_MAX_LINES: usize = 400;

#[derive(Clone, Copy, Debug)]
struct ActiveTouch {
    id: u64,
    start_pos: LogicalPosition,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NormAction {
    Dispatch(SlintWindowEvent),
}

/// Pure, unit-testable state machine normalizing `winit` touch/mouse events into clean Slint
/// pointer events.
#[derive(Debug)]
pub struct TouchInputNormalizer {
    is_gamescope: bool,
    active_touch: Option<ActiveTouch>,
    last_touch_at: Option<Instant>,
    last_cursor_pos: LogicalPosition,
    mouse_left_pressed: bool,
    mouse_press_pos: Option<LogicalPosition>,
    mouse_press_at: Option<Instant>,
}

impl TouchInputNormalizer {
    pub fn new(is_gamescope: bool) -> Self {
        Self {
            is_gamescope,
            active_touch: None,
            last_touch_at: None,
            last_cursor_pos: LogicalPosition::new(0.0, 0.0),
            mouse_left_pressed: false,
            mouse_press_pos: None,
            mouse_press_at: None,
        }
    }

    fn distance(a: LogicalPosition, b: LogicalPosition) -> f32 {
        let dx = a.x - b.x;
        let dy = a.y - b.y;
        (dx * dx + dy * dy).sqrt()
    }

    fn recent_touch(&self, now: Instant) -> bool {
        self.active_touch.is_some()
            || self
                .last_touch_at
                .is_some_and(|t| now.saturating_duration_since(t) <= TOUCH_MOUSE_DEDUP_WINDOW)
    }

    pub fn on_touch(
        &mut self,
        id: u64,
        phase: TouchPhase,
        pos: LogicalPosition,
        now: Instant,
    ) -> (EventResult, Vec<NormAction>) {
        let mut out = Vec::new();
        self.last_touch_at = Some(now);
        self.last_cursor_pos = pos;

        match phase {
            TouchPhase::Started => {
                // If an earlier touch or mouse press never received Ended/Released,
                // cancel its grab cleanly so Slint never gets stuck.
                if self.active_touch.take().is_some() || self.mouse_left_pressed {
                    self.mouse_left_pressed = false;
                    self.mouse_press_pos = None;
                    self.mouse_press_at = None;
                    out.push(NormAction::Dispatch(SlintWindowEvent::PointerExited));
                }
                self.active_touch = Some(ActiveTouch { id, start_pos: pos });
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerMoved { position: pos }));
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerPressed {
                    position: pos,
                    button: PointerEventButton::Left,
                }));
            }
            TouchPhase::Moved => {
                if let Some(active) = self.active_touch
                    && active.id == id
                {
                    out.push(NormAction::Dispatch(SlintWindowEvent::PointerMoved {
                        position: pos,
                    }));
                }
            }
            TouchPhase::Ended => {
                if let Some(active) = self.active_touch {
                    if active.id == id {
                        self.active_touch = None;
                        let release_pos =
                            if Self::distance(active.start_pos, pos) <= TAP_SLOP_LOGICAL_PX {
                                active.start_pos
                            } else {
                                pos
                            };
                        out.push(NormAction::Dispatch(SlintWindowEvent::PointerMoved {
                            position: release_pos,
                        }));
                        out.push(NormAction::Dispatch(SlintWindowEvent::PointerReleased {
                            position: release_pos,
                            button: PointerEventButton::Left,
                        }));
                        out.push(NormAction::Dispatch(SlintWindowEvent::PointerExited));
                    }
                }
            }
            TouchPhase::Cancelled => {
                if let Some(active) = self.active_touch
                    && active.id == id
                {
                    self.active_touch = None;
                    out.push(NormAction::Dispatch(SlintWindowEvent::PointerExited));
                }
            }
        }

        // Always prevent default so Slint's multi-touch TouchState never runs and never deadlocks.
        (EventResult::PreventDefault, out)
    }

    pub fn on_cursor_moved(
        &mut self,
        pos: LogicalPosition,
    ) -> (EventResult, Vec<NormAction>) {
        self.last_cursor_pos = pos;
        if self.active_touch.is_some() {
            // Suppress XWayland's emulated cursor move while a real touch is active.
            (EventResult::PreventDefault, Vec::new())
        } else {
            (EventResult::Propagate, Vec::new())
        }
    }

    pub fn on_cursor_left(&mut self) -> (EventResult, Vec<NormAction>) {
        if self.active_touch.is_some() || self.mouse_left_pressed {
            // Do not let Gamescope's cursor auto-hide cancel an in-progress tap/press.
            (EventResult::PreventDefault, Vec::new())
        } else {
            (EventResult::Propagate, Vec::new())
        }
    }

    pub fn on_mouse_input(
        &mut self,
        state: ElementState,
        button: MouseButton,
        now: Instant,
    ) -> (EventResult, Vec<NormAction>) {
        if button != MouseButton::Left {
            return (EventResult::Propagate, Vec::new());
        }
        if self.recent_touch(now) {
            return (EventResult::PreventDefault, Vec::new());
        }

        let mut out = Vec::new();
        match state {
            ElementState::Pressed => {
                if self.mouse_left_pressed {
                    // Previous ButtonRelease was dropped: break any stuck TouchArea grab first.
                    out.push(NormAction::Dispatch(SlintWindowEvent::PointerExited));
                }
                self.mouse_left_pressed = true;
                self.mouse_press_pos = Some(self.last_cursor_pos);
                self.mouse_press_at = Some(now);
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerMoved {
                    position: self.last_cursor_pos,
                }));
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerPressed {
                    position: self.last_cursor_pos,
                    button: PointerEventButton::Left,
                }));
                (EventResult::PreventDefault, out)
            }
            ElementState::Released => {
                let was_pressed = self.mouse_left_pressed;
                self.mouse_left_pressed = false;
                let press_pos = self.mouse_press_pos.take();
                let press_at = self.mouse_press_at.take();
                if !was_pressed {
                    return (EventResult::PreventDefault, out);
                }
                let release_pos = if self.is_gamescope
                    && let (Some(p0), Some(t0)) = (press_pos, press_at)
                    && now.saturating_duration_since(t0) <= GAMESCOPE_MOUSE_TAP_MAX_DURATION
                    && Self::distance(p0, self.last_cursor_pos) <= TAP_SLOP_LOGICAL_PX
                {
                    p0
                } else {
                    self.last_cursor_pos
                };
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerMoved {
                    position: release_pos,
                }));
                out.push(NormAction::Dispatch(SlintWindowEvent::PointerReleased {
                    position: release_pos,
                    button: PointerEventButton::Left,
                }));
                (EventResult::PreventDefault, out)
            }
        }
    }

    pub fn on_focused(&mut self, focused: bool) -> (EventResult, Vec<NormAction>) {
        let mut out = Vec::new();
        if !focused && (self.active_touch.take().is_some() || self.mouse_left_pressed) {
            self.mouse_left_pressed = false;
            self.mouse_press_pos = None;
            self.mouse_press_at = None;
            out.push(NormAction::Dispatch(SlintWindowEvent::PointerExited));
        }
        (EventResult::Propagate, out)
    }
}

struct InputTraceLogger {
    file: Option<File>,
    lines_written: usize,
    started_at: Instant,
}

impl InputTraceLogger {
    fn open(path: Option<PathBuf>) -> Self {
        let file = path.and_then(|p| {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            File::create(p).ok()
        });
        Self {
            file,
            lines_written: 0,
            started_at: Instant::now(),
        }
    }

    fn log(&mut self, msg: &str) {
        if self.lines_written >= DEBUG_LOG_MAX_LINES {
            return;
        }
        if let Some(f) = self.file.as_mut() {
            let ms = self.started_at.elapsed().as_millis();
            let _ = writeln!(f, "[{ms:06}ms] {msg}");
            self.lines_written += 1;
        }
    }
}

/// Install the Gamescope/XWayland touch & pointer normalizer onto the Slint window.
pub fn install<W: ComponentHandle>(win: &W, is_gamescope: bool, cache_dir: &Path) {
    let trace_enabled = is_gamescope || std::env::var_os("DECKSHARE_DEBUG_INPUT").is_some();
    let trace_path = trace_enabled.then(|| cache_dir.join("touch-debug.log"));
    let mut logger = InputTraceLogger::open(trace_path);
    let init_size = win.window().size();
    let init_scale = win.window().scale_factor();
    logger.log(&format!(
        "installed touch normalizer is_gamescope={is_gamescope} scale={init_scale:.3} phys={}x{} WINIT_X11_SCALE_FACTOR={:?} SLINT_SCALE_FACTOR={:?} DISPLAY={:?} WAYLAND_DISPLAY={:?} GAMESCOPE_WAYLAND_DISPLAY={:?}",
        init_size.width,
        init_size.height,
        std::env::var("WINIT_X11_SCALE_FACTOR").ok(),
        std::env::var("SLINT_SCALE_FACTOR").ok(),
        std::env::var("DISPLAY").ok(),
        std::env::var("WAYLAND_DISPLAY").ok(),
        std::env::var("GAMESCOPE_WAYLAND_DISPLAY").ok(),
    ));

    let mut normalizer = TouchInputNormalizer::new(is_gamescope);

    win.window().on_winit_window_event(move |slint_win, event| {
        let scale = slint_win.scale_factor().max(0.1) as f64;
        let now = Instant::now();

        let (result, actions) = match event {
            WinitWindowEvent::Touch(touch) => {
                let pos = LogicalPosition::new(
                    (touch.location.x / scale) as f32,
                    (touch.location.y / scale) as f32,
                );
                logger.log(&format!(
                    "Touch id={} phase={:?} logical=({:.1},{:.1})",
                    touch.id, touch.phase, pos.x, pos.y
                ));
                normalizer.on_touch(touch.id, touch.phase, pos, now)
            }
            WinitWindowEvent::CursorMoved { position, .. } => {
                let pos = LogicalPosition::new(
                    (position.x / scale) as f32,
                    (position.y / scale) as f32,
                );
                normalizer.on_cursor_moved(pos)
            }
            WinitWindowEvent::CursorLeft { .. } => {
                logger.log("CursorLeft");
                normalizer.on_cursor_left()
            }
            WinitWindowEvent::MouseInput { state, button, .. } => {
                logger.log(&format!(
                    "MouseInput button={:?} state={:?} cursor=({:.1},{:.1})",
                    button, state, normalizer.last_cursor_pos.x, normalizer.last_cursor_pos.y
                ));
                normalizer.on_mouse_input(*state, *button, now)
            }
            WinitWindowEvent::Focused(focused) => {
                logger.log(&format!("Focused({focused})"));
                normalizer.on_focused(*focused)
            }
            WinitWindowEvent::Resized(sz) => {
                logger.log(&format!("Resized phys={}x{} scale={scale:.3}", sz.width, sz.height));
                return EventResult::Propagate;
            }
            WinitWindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                logger.log(&format!("ScaleFactorChanged new={scale_factor:.3} cur={scale:.3}"));
                return EventResult::Propagate;
            }
            _ => return EventResult::Propagate,
        };

        for NormAction::Dispatch(ev) in actions {
            let _ = slint_win.try_dispatch_event(ev);
        }
        result
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f32, y: f32) -> LogicalPosition {
        LogicalPosition::new(x, y)
    }

    #[test]
    fn missed_touch_ends_never_deadlock() {
        let mut n = TouchInputNormalizer::new(true);
        let t0 = Instant::now();

        // Simulate 5 taps where the first 4 NEVER send TouchPhase::Ended (XWayland drop)
        for id in 1..=5u64 {
            let pos = pt(100.0 * id as f32, 200.0);
            let (res, actions) = n.on_touch(id, TouchPhase::Started, pos, t0 + Duration::from_millis(id * 200));
            assert!(matches!(res, EventResult::PreventDefault));
            if id == 1 {
                assert_eq!(actions.len(), 2);
            } else {
                // Previous leaked touch is cleanly exited before new press
                assert_eq!(actions[0], NormAction::Dispatch(SlintWindowEvent::PointerExited));
                assert_eq!(
                    actions[2],
                    NormAction::Dispatch(SlintWindowEvent::PointerPressed {
                        position: pos,
                        button: PointerEventButton::Left,
                    })
                );
            }
        }

        // 5th tap ends cleanly and fires PointerReleased at its position
        let (res, actions) = n.on_touch(5, TouchPhase::Ended, pt(504.0, 203.0), t0 + Duration::from_millis(1050));
        assert!(matches!(res, EventResult::PreventDefault));
        assert_eq!(
            actions[1],
            NormAction::Dispatch(SlintWindowEvent::PointerReleased {
                position: pt(500.0, 200.0), // snapped within 18px tap slop
                button: PointerEventButton::Left,
            })
        );
    }

    #[test]
    fn cursor_left_during_active_touch_is_suppressed() {
        let mut n = TouchInputNormalizer::new(true);
        let t0 = Instant::now();
        let _ = n.on_touch(1, TouchPhase::Started, pt(50.0, 60.0), t0);
        let (res, actions) = n.on_cursor_left();
        assert!(matches!(res, EventResult::PreventDefault));
        assert!(actions.is_empty());

        let (_, end_actions) = n.on_touch(1, TouchPhase::Ended, pt(50.0, 60.0), t0 + Duration::from_millis(40));
        assert!(end_actions.iter().any(|a| matches!(
            a,
            NormAction::Dispatch(SlintWindowEvent::PointerReleased { .. })
        )));
    }

    #[test]
    fn emulated_mouse_after_touch_is_deduplicated() {
        let mut n = TouchInputNormalizer::new(true);
        let t0 = Instant::now();
        let _ = n.on_touch(1, TouchPhase::Started, pt(80.0, 90.0), t0);
        let _ = n.on_touch(1, TouchPhase::Ended, pt(80.0, 90.0), t0 + Duration::from_millis(20));

        let (res, actions) =
            n.on_mouse_input(ElementState::Pressed, MouseButton::Left, t0 + Duration::from_millis(35));
        assert!(matches!(res, EventResult::PreventDefault));
        assert!(actions.is_empty());

        // After dedup window expires, normal mouse input works
        let (res2, actions2) =
            n.on_mouse_input(ElementState::Pressed, MouseButton::Left, t0 + Duration::from_millis(200));
        assert!(matches!(res2, EventResult::PreventDefault));
        assert!(actions2.iter().any(|a| matches!(
            a,
            NormAction::Dispatch(SlintWindowEvent::PointerPressed { .. })
        )));
    }

    #[test]
    fn missed_mouse_release_recovers_on_next_press() {
        let mut n = TouchInputNormalizer::new(true);
        let t0 = Instant::now();
        let _ = n.on_cursor_moved(pt(10.0, 10.0));
        let _ = n.on_mouse_input(ElementState::Pressed, MouseButton::Left, t0);
        // Release dropped; user taps elsewhere
        let _ = n.on_cursor_moved(pt(300.0, 400.0));
        let (_, actions) = n.on_mouse_input(ElementState::Pressed, MouseButton::Left, t0 + Duration::from_millis(300));
        assert_eq!(actions[0], NormAction::Dispatch(SlintWindowEvent::PointerExited));
        assert_eq!(
            actions[2],
            NormAction::Dispatch(SlintWindowEvent::PointerPressed {
                position: pt(300.0, 400.0),
                button: PointerEventButton::Left,
            })
        );
    }

    #[test]
    fn focus_loss_clears_active_touch() {
        let mut n = TouchInputNormalizer::new(true);
        let t0 = Instant::now();
        let _ = n.on_touch(7, TouchPhase::Started, pt(20.0, 30.0), t0);
        let (res, actions) = n.on_focused(false);
        assert!(matches!(res, EventResult::Propagate));
        assert_eq!(actions, vec![NormAction::Dispatch(SlintWindowEvent::PointerExited)]);
        assert!(n.active_touch.is_none());
    }
}
