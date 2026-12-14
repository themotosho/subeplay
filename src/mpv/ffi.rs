#![allow(dead_code, non_camel_case_types)]

use std::ffi::{c_char, c_double, c_int, c_uint, c_void, CStr};
use std::ptr;

#[repr(C)]
pub struct mpv_handle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct mpv_render_context {
    _private: [u8; 0],
}

pub const MPV_ERROR_SUCCESS: c_int = 0;

pub const MPV_FORMAT_NONE: c_int = 0;
pub const MPV_FORMAT_STRING: c_int = 1;
pub const MPV_FORMAT_OSD_STRING: c_int = 2;
pub const MPV_FORMAT_FLAG: c_int = 3;
pub const MPV_FORMAT_INT64: c_int = 4;
pub const MPV_FORMAT_DOUBLE: c_int = 5;

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_START_FILE: c_int = 6;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_IDLE: c_int = 11;
pub const MPV_EVENT_VIDEO_RECONFIG: c_int = 17;
pub const MPV_EVENT_AUDIO_RECONFIG: c_int = 18;
pub const MPV_EVENT_SEEK: c_int = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: c_int = 22;

pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_QUIT: c_int = 3;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;
pub const MPV_END_FILE_REASON_REDIRECT: c_int = 5;

pub const MPV_RENDER_PARAM_INVALID: c_int = 0;
pub const MPV_RENDER_PARAM_API_TYPE: c_int = 1;
pub const MPV_RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
pub const MPV_RENDER_PARAM_OPENGL_FBO: c_int = 3;
pub const MPV_RENDER_PARAM_FLIP_Y: c_int = 4;
pub const MPV_RENDER_PARAM_DEPTH: c_int = 5;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;

pub const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

pub const MPV_RENDER_API_TYPE_OPENGL: &[u8] = b"opengl\0";

#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_event_property {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_event_log_message {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
pub struct mpv_event_end_file {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[repr(C)]
pub struct mpv_render_param {
    pub param_type: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_init_params {
    pub get_proc_address:
        Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_fbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

pub type mpv_render_update_fn = Option<unsafe extern "C" fn(cb_ctx: *mut c_void)>;

extern "C" {
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_free(data: *mut c_void);

    pub fn mpv_create() -> *mut mpv_handle;
    pub fn mpv_initialize(ctx: *mut mpv_handle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut mpv_handle);

    pub fn mpv_set_option_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;

    pub fn mpv_command(ctx: *mut mpv_handle, args: *const *const c_char) -> c_int;
    pub fn mpv_command_async(
        ctx: *mut mpv_handle,
        reply_userdata: u64,
        args: *const *const c_char,
    ) -> c_int;

    pub fn mpv_set_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_set_property_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_get_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: c_int,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_get_property_string(ctx: *mut mpv_handle, name: *const c_char) -> *mut c_char;

    pub fn mpv_observe_property(
        mpv: *mut mpv_handle,
        reply_userdata: u64,
        name: *const c_char,
        format: c_int,
    ) -> c_int;

    pub fn mpv_request_log_messages(ctx: *mut mpv_handle, min_level: *const c_char) -> c_int;
    pub fn mpv_wait_event(ctx: *mut mpv_handle, timeout: c_double) -> *mut mpv_event;

    pub fn mpv_render_context_create(
        res: *mut *mut mpv_render_context,
        mpv: *mut mpv_handle,
        params: *mut mpv_render_param,
    ) -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: *mut mpv_render_context,
        callback: mpv_render_update_fn,
        callback_ctx: *mut c_void,
    );
    pub fn mpv_render_context_update(ctx: *mut mpv_render_context) -> u64;
    pub fn mpv_render_context_render(
        ctx: *mut mpv_render_context,
        params: *mut mpv_render_param,
    ) -> c_int;
    pub fn mpv_render_context_free(ctx: *mut mpv_render_context);
}

pub fn error_string(code: c_int) -> String {
    unsafe {
        let ptr = mpv_error_string(code);
        if ptr.is_null() {
            format!("mpv error ({code})")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

/// libmpv requires LC_NUMERIC to be set to "C".
pub fn ensure_c_numeric_locale() {
    #[cfg(unix)]
    unsafe {
        libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
    }
}

/// Cross-platform OpenGL proc address loader passed to libmpv.
#[cfg(target_os = "macos")]
pub unsafe extern "C" fn gl_get_proc_address(
    _ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    use std::sync::OnceLock;
    static GL_HANDLE: OnceLock<usize> = OnceLock::new();

    let handle = *GL_HANDLE.get_or_init(|| {
        let path = b"/System/Library/Frameworks/OpenGL.framework/OpenGL\0";
        let h = libc::dlopen(path.as_ptr() as *const c_char, libc::RTLD_LAZY | libc::RTLD_LOCAL);
        h as usize
    }) as *mut c_void;

    if !handle.is_null() {
        let sym = libc::dlsym(handle, name);
        if !sym.is_null() {
            return sym;
        }
    }
    libc::dlsym(libc::RTLD_DEFAULT, name)
}

#[cfg(target_os = "windows")]
pub unsafe extern "C" fn gl_get_proc_address(
    _ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    use windows_sys::Win32::Graphics::OpenGL::wglGetProcAddress;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    let proc = wglGetProcAddress(name as *const u8);
    if let Some(p) = proc {
        let addr = p as usize;
        // wglGetProcAddress may return sentinel error codes 1, 2, 3, or -1.
        if addr > 3 && addr != usize::MAX {
            return addr as *mut c_void;
        }
    }

    let module = GetModuleHandleA(b"opengl32.dll\0".as_ptr());
    if !module.is_null() {
        if let Some(p) = GetProcAddress(module, name as *const u8) {
            return p as *mut c_void;
        }
    }
    ptr::null_mut()
}

#[cfg(all(unix, not(target_os = "macos")))]
pub unsafe extern "C" fn gl_get_proc_address(
    _ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    type GlxGetProc = unsafe extern "C" fn(*const u8) -> *mut c_void;
    use std::sync::OnceLock;

    static GLX_PROC: OnceLock<Option<GlxGetProc>> = OnceLock::new();
    let get_proc = *GLX_PROC.get_or_init(|| {
        for lib_name in [b"libGL.so.1\0".as_slice(), b"libEGL.so.1\0".as_slice()] {
            let h = libc::dlopen(
                lib_name.as_ptr() as *const c_char,
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if !h.is_null() {
                for sym_name in [
                    b"glXGetProcAddressARB\0".as_slice(),
                    b"glXGetProcAddress\0".as_slice(),
                    b"eglGetProcAddress\0".as_slice(),
                ] {
                    let sym = libc::dlsym(h, sym_name.as_ptr() as *const c_char);
                    if !sym.is_null() {
                        return Some(std::mem::transmute::<*mut c_void, GlxGetProc>(sym));
                    }
                }
            }
        }
        None
    });

    if let Some(f) = get_proc {
        let p = f(name as *const u8);
        if !p.is_null() {
            return p;
        }
    }
    libc::dlsym(libc::RTLD_DEFAULT, name)
}

#[allow(dead_code)]
pub fn _check_types(_x: c_uint) -> *mut c_void {
    ptr::null_mut()
}
