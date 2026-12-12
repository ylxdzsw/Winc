//! GTK 3 fallback. Keep initialization and all dialogs on one thread, separate
//! from both winit and the short-lived D-Bus request threads.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::{LazyLock, mpsc};

use super::Request;

type Object = *mut c_void;
type Text = *const c_char;

dlib::dlopen_external_library!(Gtk,
    functions:
        fn gtk_disable_setlocale() -> (),
        fn gtk_init_check(*mut c_int, *mut *mut *mut c_char) -> c_int,
        fn gtk_file_chooser_native_new(Text, Object, c_int, Text, Text) -> Object,
        fn gtk_file_chooser_set_current_folder(Object, Text) -> c_int,
        fn gtk_file_chooser_set_current_name(Object, Text) -> (),
        fn gtk_file_chooser_set_do_overwrite_confirmation(Object, c_int) -> (),
        fn gtk_file_filter_new() -> Object,
        fn gtk_file_filter_set_name(Object, Text) -> (),
        fn gtk_file_filter_add_pattern(Object, Text) -> (),
        fn gtk_file_chooser_add_filter(Object, Object) -> (),
        fn gtk_native_dialog_run(Object) -> c_int,
        fn gtk_file_chooser_get_filename(Object) -> *mut c_char,
        fn g_object_unref(Object) -> (),
        fn g_free(Object) -> (),
        fn g_main_context_iteration(Object, c_int) -> c_int,
);

type Done = Box<dyn FnOnce(Result<Option<PathBuf>, Option<String>>) + Send>;

pub(super) fn choose(
    request: Request,
    done: impl FnOnce(Result<Option<PathBuf>, Option<String>>) + Send + 'static,
) {
    static QUEUE: LazyLock<mpsc::Sender<(Request, Done)>> = LazyLock::new(|| {
        let (tx, rx) = mpsc::channel::<(Request, Done)>();
        std::thread::spawn(move || {
            // SAFETY: GTK 3 ABI above. Keep the library loaded on this thread;
            // don't change the editor's process-wide locale during GTK init.
            let library = unsafe { Gtk::open("libgtk-3.so.0") }.ok();
            // SAFETY: GTK accepts null argc/argv. No other thread uses GTK.
            let gtk = library.as_ref().filter(|gtk| unsafe {
                (gtk.gtk_disable_setlocale)();
                (gtk.gtk_init_check)(null_mut(), null_mut()) != 0
            });
            for (request, done) in rx {
                done(gtk.ok_or(None).and_then(|gtk| gtk.show(request)));
            }
        });
        tx
    });
    if let Err(mpsc::SendError((_, done))) = QUEUE.send((request, Box::new(done))) {
        done(Err(None));
    }
}

impl Gtk {
    fn show(&self, request: Request) -> Result<Option<PathBuf>, Option<String>> {
        const OPEN: c_int = 0;
        const SAVE: c_int = 1;
        const SELECT_FOLDER: c_int = 2;
        const ACCEPT: c_int = -3;
        let action = if request.directory {
            SELECT_FOLDER
        } else if request.name.is_some() {
            SAVE
        } else {
            OPEN
        };
        let title = CString::new(request.title).map_err(|e| Some(e.to_string()))?;
        // SAFETY: All strings are NUL-terminated and copied by GTK. The chooser
        // owns its filter; we own the dialog and the returned filename.
        unsafe {
            let dialog = (self.gtk_file_chooser_native_new)(
                title.as_ptr(),
                null_mut(),
                action,
                null(),
                null(),
            );
            if dialog.is_null() {
                return Err(None);
            }
            if let Some(dir) = request.dir {
                (self.gtk_file_chooser_set_current_folder)(dialog, dir.as_ptr().cast());
            }
            if let Some(name) = request.name {
                (self.gtk_file_chooser_set_do_overwrite_confirmation)(dialog, 1);
                if let Ok(name) = CString::new(name) {
                    (self.gtk_file_chooser_set_current_name)(dialog, name.as_ptr());
                }
            }
            if let Some((label, patterns)) = request.filter {
                let filter = (self.gtk_file_filter_new)();
                if let Ok(label) = CString::new(label) {
                    (self.gtk_file_filter_set_name)(filter, label.as_ptr());
                }
                for (_, pattern) in patterns {
                    if let Ok(pattern) = CString::new(pattern) {
                        (self.gtk_file_filter_add_pattern)(filter, pattern.as_ptr());
                    }
                }
                (self.gtk_file_chooser_add_filter)(dialog, filter);
            }
            let mut path = None;
            if (self.gtk_native_dialog_run)(dialog) == ACCEPT {
                let filename = (self.gtk_file_chooser_get_filename)(dialog);
                if !filename.is_null() {
                    path = Some(PathBuf::from(OsStr::from_bytes(
                        CStr::from_ptr(filename).to_bytes(),
                    )));
                    (self.g_free)(filename.cast());
                }
            }
            (self.g_object_unref)(dialog);
            // Process pending window destruction before waiting for another request.
            while (self.g_main_context_iteration)(null_mut(), 0) != 0 {}
            Ok(path)
        }
    }
}
