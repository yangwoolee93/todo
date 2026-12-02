use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::sel;
use objc2_app_kit::{NSApplication, NSEvent, NSEventMask, NSEventType};
use tauri::{AppHandle, Emitter, Manager, RunEvent, Window, WindowEvent};

static QUITTING: AtomicBool = AtomicBool::new(false);
static APP: OnceLock<AppHandle> = OnceLock::new();

pub fn install(app: &AppHandle) {
    let _ = APP.set(app.clone());
    install_mouse();
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(delegate) = app.delegate() else {
        return;
    };
    let class = unsafe { &*(objc2::rc::Retained::as_ptr(&delegate) as *const AnyObject) }.class();
    let selector = sel!(applicationShouldTerminate:);
    if class.instance_method(selector).is_some() {
        return;
    }
    let imp: Imp = unsafe {
        std::mem::transmute(
            application_should_terminate
                as unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> usize,
        )
    };
    unsafe {
        let _ = class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            imp,
            c"Q@:@".as_ptr().cast(),
        );
    }
}

unsafe extern "C-unwind" fn application_should_terminate(
    _this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
) -> usize {
    QUITTING.store(true, Ordering::SeqCst);
    1
}

fn install_mouse() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let mask = NSEventMask::OtherMouseDown
        .union(NSEventMask::OtherMouseUp)
        .union(NSEventMask::OtherMouseDragged)
        .union(NSEventMask::SystemDefined)
        .union(NSEventMask::Swipe);
    let block = RcBlock::new(|event: NonNull<NSEvent>| -> *mut NSEvent {
        let event_ref = unsafe { event.as_ref() };
        match history_button(event_ref) {
            HistoryButton::Pass => event.as_ptr(),
            HistoryButton::Eat => std::ptr::null_mut(),
            HistoryButton::Step(direction) => {
                emit_step(direction);
                std::ptr::null_mut()
            }
        }
    });
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    std::mem::forget(block);
    if let Some(monitor) = monitor {
        std::mem::forget(monitor);
    }
}

enum HistoryButton {
    Pass,
    Eat,
    Step(&'static str),
}

fn emit_step(direction: &'static str) {
    static LAST_STEP: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0);
    let previous = LAST_STEP.load(Ordering::Relaxed);
    if now.saturating_sub(previous) < 120 {
        return;
    }
    LAST_STEP.store(now, Ordering::Relaxed);
    if let Some(app) = APP.get() {
        let _ = app.emit("history-step", direction);
    }
}

fn history_button(event: &NSEvent) -> HistoryButton {
    match event.r#type() {
        NSEventType::OtherMouseDown => match event.buttonNumber() {
            3 => HistoryButton::Step("back"),
            4 => HistoryButton::Step("forward"),
            _ => HistoryButton::Pass,
        },
        NSEventType::OtherMouseUp | NSEventType::OtherMouseDragged => {
            if matches!(event.buttonNumber(), 3 | 4) {
                HistoryButton::Eat
            } else {
                HistoryButton::Pass
            }
        }
        NSEventType::SystemDefined => {
            if event.subtype().0 != 7 {
                return HistoryButton::Pass;
            }
            let direction = match event.data1() {
                8 => "back",
                16 => "forward",
                _ => return HistoryButton::Pass,
            };
            if event.data2() != 0 {
                HistoryButton::Step(direction)
            } else {
                HistoryButton::Eat
            }
        }
        NSEventType::Swipe => {
            let dx = event.deltaX();
            if dx > 0.5 {
                HistoryButton::Step("back")
            } else if dx < -0.5 {
                HistoryButton::Step("forward")
            } else {
                HistoryButton::Pass
            }
        }
        _ => HistoryButton::Pass,
    }
}

pub fn on_window(window: &Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        if QUITTING.load(Ordering::SeqCst) {
            return;
        }
        api.prevent_close();
        let _ = window.hide();
    }
}

pub fn on_run(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            if !has_visible_windows {
                reveal(app);
            }
        }
        RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() && !QUITTING.load(Ordering::SeqCst) {
                api.prevent_exit();
            }
        }
        _ => {}
    }
}

fn reveal(app: &AppHandle) {
    let Some(window) = app
        .get_webview_window("main")
        .or_else(|| app.webview_windows().into_values().next())
    else {
        return;
    };
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}
