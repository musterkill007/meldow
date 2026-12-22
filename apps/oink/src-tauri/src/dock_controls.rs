//! Add optional delegate methods without replacing Tao's delegate: the Dock
//! menu, and the answer to a Quit that macOS sends to this process.
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSMenu};
use std::cell::RefCell;
use tauri::Manager;
thread_local! { static MENU: RefCell<Option<oink_agent::native_controls::macos::Menu>> = const {RefCell::new(None)}; }
thread_local! { static APP: RefCell<Option<tauri::AppHandle>> = const {RefCell::new(None)}; }
/// `NSTerminateNow`.
const TERMINATE_NOW: usize = 1;
/// How long a Quit from macOS waits for the backend to take the stop request.
const STOP_REQUEST: std::time::Duration = std::time::Duration::from_secs(2);
unsafe extern "C-unwind" fn dock_menu(_this: *mut AnyObject, _sel: Sel, _app: *mut NSApplication) -> *const NSMenu {
    MENU.with(|slot| slot.borrow().as_ref().map_or(std::ptr::null(), |m| &*m.menu))
}
/// The Quit item macOS puts in the Dock menu, Command-Tab then Q, and a logout
/// reach this interface process alone. Tao has no `applicationShouldTerminate:`,
/// so the interface left and the backend went on sharing under a product the
/// user had just quit. Such a Quit now stops the backend as Command-Q does.
unsafe extern "C-unwind" fn should_terminate(_this: *mut AnyObject, _sel: Sel, _app: *mut NSApplication) -> usize {
    APP.with(|slot| {
        if let Some(app) = slot.borrow().as_ref() {
            stop_backend(app);
        }
    });
    TERMINATE_NOW
}
fn stop_backend(app: &tauri::AppHandle) {
    let backend = app.state::<crate::app::Backend>();
    // An uninstall stops the backend itself and keeps this process for its report.
    if backend.uninstalling.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let Some(remote) = backend.remote.clone() else {
        return;
    };
    // The reply says only that the request arrived. A backend that does not
    // answer must not hold up this process, or a logout with it.
    let (sent, reply) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sent.send(remote.request_stop());
    });
    match reply.recv_timeout(STOP_REQUEST) {
        Ok(Ok(())) => tracing::info!("macOS asked the interface to quit; backend stop requested"),
        Ok(Err(error)) => {
            tracing::warn!(%error, "macOS asked the interface to quit; the backend refused the stop request")
        }
        Err(_) => tracing::warn!("macOS asked the interface to quit; the backend did not answer the stop request"),
    }
}
/// Add one optional delegate method that the class does not have yet.
///
/// # Safety
/// `implementation` must follow the ABI that `encoding` and `selector` name.
unsafe fn add_method(class: &AnyClass, selector: Sel, implementation: Imp, encoding: &std::ffi::CStr) -> bool {
    class.instance_method(selector).is_some()
        // SAFETY: the caller pairs the implementation with its encoding, and the
        // method is added only while the class has none for this selector.
        || unsafe {
            objc2::ffi::class_addMethod(
                class as *const AnyClass as *mut AnyClass,
                selector,
                implementation,
                encoding.as_ptr(),
            )
        }
        .as_bool()
}
pub fn update(app: &tauri::AppHandle, model: &oink_agent::native_controls::Model) {
    let mtm = MainThreadMarker::new().expect("Dock menu on main thread");
    let application = NSApplication::sharedApplication(mtm);
    let Some(delegate) = application.delegate() else {
        return;
    };
    let object: &AnyObject = (*delegate).as_ref();
    let class = object.class();
    // SAFETY: the callback follows applicationShouldTerminate:'s ABI, an
    // NSUInteger reply for one object argument, and reads main-thread storage.
    let quits = unsafe {
        add_method(
            class,
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication) -> usize, Imp>(
                should_terminate,
            ),
            c"Q@:@",
        )
    };
    // SAFETY: the callback follows applicationDockMenu:'s object-return/
    // object-argument ABI and returns a menu retained in main-thread storage
    // for AppKit tracking.
    let added = unsafe {
        add_method(
            class,
            sel!(applicationDockMenu:),
            std::mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSApplication) -> *const NSMenu,
                Imp,
            >(dock_menu),
            c"@@:@",
        )
    };
    let first = APP.with(|slot| slot.borrow_mut().replace(app.clone())).is_none();
    if first && (quits || added) {
        // AppKit may note what a delegate answers when the delegate is set.
        // Setting the same delegate once more makes it look again.
        application.setDelegate(Some(&delegate));
    }
    if !quits {
        tracing::warn!("could not install the answer to a Quit from macOS");
    }
    if !added {
        tracing::warn!("could not install Dock controls");
        return;
    }
    let handle = app.clone();
    MENU.with(|slot| {
        *slot.borrow_mut() = Some(oink_agent::native_controls::macos::Menu::new(
            model,
            move |id| crate::native_controls::invoke(&handle, id),
            mtm,
        ))
    });
}
