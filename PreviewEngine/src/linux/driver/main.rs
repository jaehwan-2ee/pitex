/* Pitex embedded preview engine — session driver.
 *
 * Long-lived helper spawned by Pitex per workspace preview session. Reads
 * JSON-line requests on stdin (buffer updates, artifact releases), drives
 * the TeXpresso-derived checkpointing XeTeX engine, converts its XDV output
 * to PDF with the Pitex writer and publishes preview artifacts atomically
 * into per-publication directories under --out. See PreviewEngine/PROTOCOL.md.
 *
 * The update/close handling follows TeXpresso's frontend (interpret_open /
 * interpret_close in src/frontend/main.c, MIT, Frédéric Bour); everything
 * else here is Pitex-authored (AGPL-3.0-or-later). */
// Translated from driver/main.c with C2Rust 0.22.1.
use ::libc;
extern "C" {
    pub type __dirstream;
    pub type _IO_wide_data;
    pub type _IO_codecvt;
    pub type _IO_marker;
    pub type filesystem_s;
    pub type xdv_index;
    pub type tex_engine;
    pub type xdv2pdf;
    fn closedir(__dirp: *mut DIR) -> ::core::ffi::c_int;
    fn opendir(__name: *const ::core::ffi::c_char) -> *mut DIR;
    fn readdir(__dirp: *mut DIR) -> *mut dirent;
    fn __errno_location() -> *mut ::core::ffi::c_int;
    fn open(
        __file: *const ::core::ffi::c_char,
        __oflag: ::core::ffi::c_int,
        ...
    ) -> ::core::ffi::c_int;
    fn poll(
        __fds: *mut pollfd,
        __nfds: nfds_t,
        __timeout: ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn signal(__sig: ::core::ffi::c_int, __handler: __sighandler_t) -> __sighandler_t;
    fn kill(__pid: __pid_t, __sig: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn raise(__sig: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn sigaction(
        __sig: ::core::ffi::c_int,
        __act: *const sigaction,
        __oact: *mut sigaction,
    ) -> ::core::ffi::c_int;
    fn access(
        __name: *const ::core::ffi::c_char,
        __type: ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn close(__fd: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn read(
        __fd: ::core::ffi::c_int,
        __buf: *mut ::core::ffi::c_void,
        __nbytes: size_t,
    ) -> ssize_t;
    fn write(
        __fd: ::core::ffi::c_int,
        __buf: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> ssize_t;
    fn chdir(__path: *const ::core::ffi::c_char) -> ::core::ffi::c_int;
    fn dup2(__fd: ::core::ffi::c_int, __fd2: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn _exit(__status: ::core::ffi::c_int) -> !;
    fn getpid() -> __pid_t;
    fn getpgrp() -> __pid_t;
    fn readlink(
        __path: *const ::core::ffi::c_char,
        __buf: *mut ::core::ffi::c_char,
        __len: size_t,
    ) -> ssize_t;
    fn unlink(__name: *const ::core::ffi::c_char) -> ::core::ffi::c_int;
    fn rmdir(__path: *const ::core::ffi::c_char) -> ::core::ffi::c_int;
    fn ftruncate(__fd: ::core::ffi::c_int, __length: __off_t) -> ::core::ffi::c_int;
    static mut stderr: *mut FILE;
    fn rename(
        __old: *const ::core::ffi::c_char,
        __new: *const ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    fn fclose(__stream: *mut FILE) -> ::core::ffi::c_int;
    fn fopen(
        __filename: *const ::core::ffi::c_char,
        __modes: *const ::core::ffi::c_char,
    ) -> *mut FILE;
    fn fprintf(
        __stream: *mut FILE,
        __format: *const ::core::ffi::c_char,
        ...
    ) -> ::core::ffi::c_int;
    fn printf(__format: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    fn snprintf(
        __s: *mut ::core::ffi::c_char,
        __maxlen: size_t,
        __format: *const ::core::ffi::c_char,
        ...
    ) -> ::core::ffi::c_int;
    fn fputc(__c: ::core::ffi::c_int, __stream: *mut FILE) -> ::core::ffi::c_int;
    fn fwrite(
        __ptr: *const ::core::ffi::c_void,
        __size: size_t,
        __n: size_t,
        __s: *mut FILE,
    ) -> ::core::ffi::c_ulong;
    fn strtol(
        __nptr: *const ::core::ffi::c_char,
        __endptr: *mut *mut ::core::ffi::c_char,
        __base: ::core::ffi::c_int,
    ) -> ::core::ffi::c_long;
    fn malloc(__size: size_t) -> *mut ::core::ffi::c_void;
    fn calloc(__nmemb: size_t, __size: size_t) -> *mut ::core::ffi::c_void;
    fn realloc(
        __ptr: *mut ::core::ffi::c_void,
        __size: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn free(__ptr: *mut ::core::ffi::c_void);
    fn abort() -> !;
    fn exit(__status: ::core::ffi::c_int) -> !;
    fn setenv(
        __name: *const ::core::ffi::c_char,
        __value: *const ::core::ffi::c_char,
        __replace: ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn realpath(
        __name: *const ::core::ffi::c_char,
        __resolved: *mut ::core::ffi::c_char,
    ) -> *mut ::core::ffi::c_char;
    fn memcpy(
        __dest: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn memmove(
        __dest: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn memset(
        __s: *mut ::core::ffi::c_void,
        __c: ::core::ffi::c_int,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn memcmp(
        __s1: *const ::core::ffi::c_void,
        __s2: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> ::core::ffi::c_int;
    fn memchr(
        __s: *const ::core::ffi::c_void,
        __c: ::core::ffi::c_int,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn strncat(
        __dest: *mut ::core::ffi::c_char,
        __src: *const ::core::ffi::c_char,
        __n: size_t,
    ) -> *mut ::core::ffi::c_char;
    fn strcmp(
        __s1: *const ::core::ffi::c_char,
        __s2: *const ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    fn strncmp(
        __s1: *const ::core::ffi::c_char,
        __s2: *const ::core::ffi::c_char,
        __n: size_t,
    ) -> ::core::ffi::c_int;
    fn strdup(__s: *const ::core::ffi::c_char) -> *mut ::core::ffi::c_char;
    fn strrchr(
        __s: *const ::core::ffi::c_char,
        __c: ::core::ffi::c_int,
    ) -> *mut ::core::ffi::c_char;
    fn strstr(
        __haystack: *const ::core::ffi::c_char,
        __needle: *const ::core::ffi::c_char,
    ) -> *mut ::core::ffi::c_char;
    fn strlen(__s: *const ::core::ffi::c_char) -> size_t;
    fn strerror(__errnum: ::core::ffi::c_int) -> *mut ::core::ffi::c_char;
    fn stat(__file: *const ::core::ffi::c_char, __buf: *mut stat) -> ::core::ffi::c_int;
    fn fstat(__fd: ::core::ffi::c_int, __buf: *mut stat) -> ::core::ffi::c_int;
    fn mkdir(__path: *const ::core::ffi::c_char, __mode: __mode_t) -> ::core::ffi::c_int;
    fn clock_gettime(__clock_id: clockid_t, __tp: *mut timespec) -> ::core::ffi::c_int;
    fn prctl(__option: ::core::ffi::c_int, ...) -> ::core::ffi::c_int;
    fn filesystem_lookup(
        fs: *mut filesystem_t,
        path: *const ::core::ffi::c_char,
    ) -> *mut fileentry_t;
    fn filesystem_scan(
        fs: *mut filesystem_t,
        index: *mut ::core::ffi::c_int,
    ) -> *mut fileentry_t;
    fn tbuf_new(cap: size_t) -> *mut tbuf;
    fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
    fn tbuf_read_file(path: *const ::core::ffi::c_char) -> *mut tbuf;
    fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    fn tbuf_drop(b: *mut tbuf);
    fn xdv_index_new() -> *mut xdv_index;
    fn xdv_index_free(x: *mut xdv_index);
    fn xdv_index_update(
        x: *mut xdv_index,
        data: *const ::core::ffi::c_uchar,
        len: size_t,
    );
    fn xdv_index_page_count(x: *const xdv_index) -> ::core::ffi::c_int;
    fn txp_engine_new(
        engine_path: *const ::core::ffi::c_char,
        inclusion_path: *const ::core::ffi::c_char,
        tex_name: *const ::core::ffi::c_char,
    ) -> *mut tex_engine;
    fn txp_engine_free(self_0: *mut tex_engine);
    fn txp_engine_step(self_0: *mut tex_engine, restart_if_needed: bool) -> bool;
    fn txp_engine_begin_changes(self_0: *mut tex_engine);
    fn txp_engine_detect_changes(self_0: *mut tex_engine);
    fn txp_engine_scan_file(self_0: *mut tex_engine, e: *mut fileentry_t);
    fn txp_engine_end_changes(self_0: *mut tex_engine) -> bool;
    fn txp_engine_notify_file_changes(
        self_0: *mut tex_engine,
        entry: *mut fileentry_t,
        offset: ::core::ffi::c_int,
    );
    fn txp_engine_find_file(
        self_0: *mut tex_engine,
        path: *const ::core::ffi::c_char,
    ) -> *mut fileentry_t;
    fn txp_engine_get_status(self_0: *mut tex_engine) -> txp_engine_status;
    fn txp_engine_aux_dirty(self_0: *mut tex_engine) -> bool;
    fn txp_engine_start_finishing(self_0: *mut tex_engine);
    fn txp_engine_finish_convergence(self_0: *mut tex_engine) -> bool;
    fn txp_engine_xdv(self_0: *mut tex_engine) -> *mut xdv_index;
    fn txp_engine_document(self_0: *mut tex_engine) -> *mut tbuf;
    fn txp_engine_synctex(self_0: *mut tex_engine) -> *mut tbuf;
    fn txp_engine_log(self_0: *mut tex_engine) -> *mut tbuf;
    fn txp_engine_fs(self_0: *mut tex_engine) -> *mut filesystem_t;
    fn txp_engine_fd(self_0: *mut tex_engine) -> ::core::ffi::c_int;
    fn txp_engine_has_buffered_query(self_0: *mut tex_engine) -> bool;
    fn txp_engine_idle_ms(self_0: *mut tex_engine) -> ::core::ffi::c_int;
    fn txp_engine_kill_running(self_0: *mut tex_engine);
    fn txp_engine_restart(self_0: *mut tex_engine);
    fn txp_engine_last_status(self_0: *mut tex_engine) -> ::core::ffi::c_int;
    fn txp_engine_take_barrier(self_0: *mut tex_engine) -> bool;
    fn pbuf_printf(b: *mut pbuf, fmt: *const ::core::ffi::c_char, ...);
    fn json_parse(text: *const ::core::ffi::c_char, len: size_t) -> *mut json;
    fn json_free(v: *mut json);
    fn json_get(obj: *const json, key: *const ::core::ffi::c_char) -> *mut json;
    fn json_string(v: *const json) -> *const ::core::ffi::c_char;
    fn json_number(v: *const json, out: *mut ::core::ffi::c_double) -> bool;
    fn json_write_string(out: *mut pbuf, s: *const ::core::ffi::c_char, len: size_t);
    fn texlive_available() -> bool;
    fn texlive_file_path(
        name: *const ::core::ffi::c_char,
        record_dependency: *mut FILE,
    ) -> *const ::core::ffi::c_char;
    fn xdv2pdf_new(resolver: xdv_resolver) -> *mut xdv2pdf;
    fn xdv2pdf_write(
        w: *mut xdv2pdf,
        ranges: *const xdv_range,
        nranges: ::core::ffi::c_int,
        pdf: *mut pbuf,
        warnings: *mut pbuf,
    ) -> ::core::ffi::c_int;
}
pub type __uint32_t = u32;
pub type __dev_t = ::core::ffi::c_ulong;
pub type __uid_t = ::core::ffi::c_uint;
pub type __gid_t = ::core::ffi::c_uint;
pub type __ino_t = ::core::ffi::c_ulong;
pub type __mode_t = ::core::ffi::c_uint;
pub type __nlink_t = ::core::ffi::c_ulong;
pub type __off_t = ::core::ffi::c_long;
pub type __off64_t = ::core::ffi::c_long;
pub type __pid_t = ::core::ffi::c_int;
pub type __clock_t = ::core::ffi::c_long;
pub type __time_t = ::core::ffi::c_long;
pub type __clockid_t = ::core::ffi::c_int;
pub type __blksize_t = ::core::ffi::c_long;
pub type __blkcnt_t = ::core::ffi::c_long;
pub type __ssize_t = ::core::ffi::c_long;
pub type __syscall_slong_t = ::core::ffi::c_long;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct dirent {
    pub d_ino: __ino_t,
    pub d_off: __off_t,
    pub d_reclen: ::core::ffi::c_ushort,
    pub d_type: ::core::ffi::c_uchar,
    pub d_name: [::core::ffi::c_char; 256],
}
pub type DIR = __dirstream;
pub type size_t = usize;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct timespec {
    pub tv_sec: __time_t,
    pub tv_nsec: __syscall_slong_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct stat {
    pub st_dev: __dev_t,
    pub st_ino: __ino_t,
    pub st_nlink: __nlink_t,
    pub st_mode: __mode_t,
    pub st_uid: __uid_t,
    pub st_gid: __gid_t,
    pub __pad0: ::core::ffi::c_int,
    pub st_rdev: __dev_t,
    pub st_size: __off_t,
    pub st_blksize: __blksize_t,
    pub st_blocks: __blkcnt_t,
    pub st_atim: timespec,
    pub st_mtim: timespec,
    pub st_ctim: timespec,
    pub __glibc_reserved: [__syscall_slong_t; 3],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct __sigset_t {
    pub __val: [::core::ffi::c_ulong; 16],
}
pub type nfds_t = ::core::ffi::c_ulong;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pollfd {
    pub fd: ::core::ffi::c_int,
    pub events: ::core::ffi::c_short,
    pub revents: ::core::ffi::c_short,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union sigval {
    pub sival_int: ::core::ffi::c_int,
    pub sival_ptr: *mut ::core::ffi::c_void,
}
pub type __sigval_t = sigval;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct siginfo_t {
    pub si_signo: ::core::ffi::c_int,
    pub si_errno: ::core::ffi::c_int,
    pub si_code: ::core::ffi::c_int,
    pub __pad0: ::core::ffi::c_int,
    pub _sifields: C2RustUnnamed,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed {
    pub _pad: [::core::ffi::c_int; 28],
    pub _kill: C2RustUnnamed_8,
    pub _timer: C2RustUnnamed_7,
    pub _rt: C2RustUnnamed_6,
    pub _sigchld: C2RustUnnamed_5,
    pub _sigfault: C2RustUnnamed_2,
    pub _sigpoll: C2RustUnnamed_1,
    pub _sigsys: C2RustUnnamed_0,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_0 {
    pub _call_addr: *mut ::core::ffi::c_void,
    pub _syscall: ::core::ffi::c_int,
    pub _arch: ::core::ffi::c_uint,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_1 {
    pub si_band: ::core::ffi::c_long,
    pub si_fd: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_2 {
    pub si_addr: *mut ::core::ffi::c_void,
    pub si_addr_lsb: ::core::ffi::c_short,
    pub _bounds: C2RustUnnamed_3,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed_3 {
    pub _addr_bnd: C2RustUnnamed_4,
    pub _pkey: __uint32_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_4 {
    pub _lower: *mut ::core::ffi::c_void,
    pub _upper: *mut ::core::ffi::c_void,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_5 {
    pub si_pid: __pid_t,
    pub si_uid: __uid_t,
    pub si_status: ::core::ffi::c_int,
    pub si_utime: __clock_t,
    pub si_stime: __clock_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_6 {
    pub si_pid: __pid_t,
    pub si_uid: __uid_t,
    pub si_sigval: __sigval_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_7 {
    pub si_tid: ::core::ffi::c_int,
    pub si_overrun: ::core::ffi::c_int,
    pub si_sigval: __sigval_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_8 {
    pub si_pid: __pid_t,
    pub si_uid: __uid_t,
}
pub type __sighandler_t = Option<unsafe extern "C" fn(::core::ffi::c_int) -> ()>;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct sigaction {
    pub __sigaction_handler: C2RustUnnamed_9,
    pub sa_mask: __sigset_t,
    pub sa_flags: ::core::ffi::c_int,
    pub sa_restorer: Option<unsafe extern "C" fn() -> ()>,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed_9 {
    pub sa_handler: __sighandler_t,
    pub sa_sigaction: Option<
        unsafe extern "C" fn(
            ::core::ffi::c_int,
            *mut siginfo_t,
            *mut ::core::ffi::c_void,
        ) -> (),
    >,
}
pub type ssize_t = __ssize_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct _IO_FILE {
    pub _flags: ::core::ffi::c_int,
    pub _IO_read_ptr: *mut ::core::ffi::c_char,
    pub _IO_read_end: *mut ::core::ffi::c_char,
    pub _IO_read_base: *mut ::core::ffi::c_char,
    pub _IO_write_base: *mut ::core::ffi::c_char,
    pub _IO_write_ptr: *mut ::core::ffi::c_char,
    pub _IO_write_end: *mut ::core::ffi::c_char,
    pub _IO_buf_base: *mut ::core::ffi::c_char,
    pub _IO_buf_end: *mut ::core::ffi::c_char,
    pub _IO_save_base: *mut ::core::ffi::c_char,
    pub _IO_backup_base: *mut ::core::ffi::c_char,
    pub _IO_save_end: *mut ::core::ffi::c_char,
    pub _markers: *mut _IO_marker,
    pub _chain: *mut _IO_FILE,
    pub _fileno: ::core::ffi::c_int,
    pub _flags2: ::core::ffi::c_int,
    pub _old_offset: __off_t,
    pub _cur_column: ::core::ffi::c_ushort,
    pub _vtable_offset: ::core::ffi::c_schar,
    pub _shortbuf: [::core::ffi::c_char; 1],
    pub _lock: *mut ::core::ffi::c_void,
    pub _offset: __off64_t,
    pub _codecvt: *mut _IO_codecvt,
    pub _wide_data: *mut _IO_wide_data,
    pub _freeres_list: *mut _IO_FILE,
    pub _freeres_buf: *mut ::core::ffi::c_void,
    pub __pad5: size_t,
    pub _mode: ::core::ffi::c_int,
    pub _unused2: [::core::ffi::c_char; 20],
}
pub type _IO_lock_t = ();
pub type FILE = _IO_FILE;
pub type clockid_t = __clockid_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pic_cache {
    pub type_0: ::core::ffi::c_int,
    pub page: ::core::ffi::c_int,
    pub bounds: [::core::ffi::c_float; 4],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct tbuf {
    pub data: *mut ::core::ffi::c_uchar,
    pub len: size_t,
    pub cap: size_t,
    pub refs: ::core::ffi::c_int,
}
pub type accesslevel = ::core::ffi::c_uint;
pub const FILE_WRITE: accesslevel = 2;
pub const FILE_READ: accesslevel = 1;
pub const FILE_NONE: accesslevel = 0;
pub type mark_t = ::core::ffi::c_int;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct FileEntrySavedTail {
    pub was_read: bool,
    pub _align: [*mut tbuf; 0],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct fileentry_s {
    pub path: *const ::core::ffi::c_char,
    pub fs_stat: stat,
    pub fs_data: *mut tbuf,
    pub pic_cache: pic_cache,
    pub edit_data: *mut tbuf,
    pub promised: bool,
    pub edit_data_from_convergence: bool,
    pub saved: C2RustUnnamed_10,
    pub saved_tail: FileEntrySavedTail,
    pub seen: ::core::ffi::c_int,
    pub debug_rollback_invalidation: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_10 {
    pub data: *mut tbuf,
    pub level: accesslevel,
    pub snap: mark_t,
}
pub type fileentry_t = fileentry_s;
pub type filesystem_t = filesystem_s;
pub type txp_engine_status = ::core::ffi::c_uint;
pub const DOC_TERMINATED: txp_engine_status = 1;
pub const DOC_RUNNING: txp_engine_status = 0;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pbuf {
    pub data: *mut ::core::ffi::c_uchar,
    pub len: size_t,
    pub cap: size_t,
}
pub type json_type = ::core::ffi::c_uint;
pub const JSON_OBJECT: json_type = 5;
pub const JSON_ARRAY: json_type = 4;
pub const JSON_STRING: json_type = 3;
pub const JSON_NUMBER: json_type = 2;
pub const JSON_BOOL: json_type = 1;
pub const JSON_NULL: json_type = 0;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct json {
    pub type_0: json_type,
    pub b: bool,
    pub num: ::core::ffi::c_double,
    pub str_0: *mut ::core::ffi::c_char,
    pub len: size_t,
    pub items: *mut *mut json,
    pub keys: *mut *mut ::core::ffi::c_char,
    pub n: ::core::ffi::c_int,
}
pub type xdv_res_kind = ::core::ffi::c_uint;
pub const RES_IMAGE: xdv_res_kind = 6;
pub const RES_TYPE1: xdv_res_kind = 5;
pub const RES_MAP: xdv_res_kind = 4;
pub const RES_ENC: xdv_res_kind = 3;
pub const RES_VF: xdv_res_kind = 2;
pub const RES_TFM: xdv_res_kind = 1;
pub const RES_NATIVE_FONT: xdv_res_kind = 0;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct xdv_resolver {
    pub env: *mut ::core::ffi::c_void,
    pub load: Option<
        unsafe extern "C" fn(
            *mut ::core::ffi::c_void,
            *const ::core::ffi::c_char,
            xdv_res_kind,
        ) -> *mut tbuf,
    >,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct xdv_range {
    pub data: *const ::core::ffi::c_uchar,
    pub len: size_t,
    pub index: *const xdv_index,
    pub first: ::core::ffi::c_int,
    pub count: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_11 {
    pub root: [::core::ffi::c_char; 4096],
    pub main_dir: [::core::ffi::c_char; 4096],
    pub job: [::core::ffi::c_char; 256],
    pub tex_name: [::core::ffi::c_char; 256],
    pub out: [::core::ffi::c_char; 4096],
    pub engine: [::core::ffi::c_char; 4096],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct res_entry {
    pub next: *mut res_entry,
    pub name: *mut ::core::ffi::c_char,
    pub kind: ::core::ffi::c_int,
    pub path: *mut ::core::ffi::c_char,
    pub st: stat,
    pub data: *mut tbuf,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct snapshot {
    pub xdv: *mut tbuf,
    pub synctex: *mut tbuf,
    pub log: *mut tbuf,
    pub index: *mut xdv_index,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct artifact {
    pub seq: ::core::ffi::c_int,
    pub used: bool,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct merged_update {
    pub valid: bool,
    pub generation: ::core::ffi::c_longlong,
    pub n: ::core::ffi::c_int,
    pub cap: ::core::ffi::c_int,
    pub paths: *mut *mut ::core::ffi::c_char,
    pub texts: *mut *mut ::core::ffi::c_char,
    pub lens: *mut size_t,
}
pub const EINTR: ::core::ffi::c_int = 4 as ::core::ffi::c_int;
pub const EAGAIN: ::core::ffi::c_int = 11 as ::core::ffi::c_int;
pub const __S_IFMT: ::core::ffi::c_int = 0o170000 as ::core::ffi::c_int;
pub const POLLIN: ::core::ffi::c_int = 0x1 as ::core::ffi::c_int;
pub const POLLERR: ::core::ffi::c_int = 0x8 as ::core::ffi::c_int;
pub const POLLHUP: ::core::ffi::c_int = 0x10 as ::core::ffi::c_int;
pub const NULL: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<
    ::core::ffi::c_void,
>();
pub const SIG_DFL: __sighandler_t = None;
pub const SIGINT: ::core::ffi::c_int = 2 as ::core::ffi::c_int;
pub const SIGILL: ::core::ffi::c_int = 4 as ::core::ffi::c_int;
pub const SIGABRT: ::core::ffi::c_int = 6 as ::core::ffi::c_int;
pub const SIGFPE: ::core::ffi::c_int = 8 as ::core::ffi::c_int;
pub const SIGSEGV: ::core::ffi::c_int = 11 as ::core::ffi::c_int;
pub const SIGTERM: ::core::ffi::c_int = 15 as ::core::ffi::c_int;
pub const SIGHUP: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const SIGKILL: ::core::ffi::c_int = 9 as ::core::ffi::c_int;
pub const SIGPIPE: ::core::ffi::c_int = 13 as ::core::ffi::c_int;
pub const O_WRONLY: ::core::ffi::c_int = 0o1 as ::core::ffi::c_int;
pub const O_CREAT: ::core::ffi::c_int = 0o100 as ::core::ffi::c_int;
pub const O_TRUNC: ::core::ffi::c_int = 0o1000 as ::core::ffi::c_int;
pub const O_APPEND: ::core::ffi::c_int = 0o2000 as ::core::ffi::c_int;
pub const __O_CLOEXEC: ::core::ffi::c_int = 0o2000000 as ::core::ffi::c_int;
pub const O_CLOEXEC: ::core::ffi::c_int = __O_CLOEXEC;
pub const SIGBUS: ::core::ffi::c_int = 7 as ::core::ffi::c_int;
pub const true_0: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const false_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
pub const SA_RESETHAND: ::core::ffi::c_uint = 0x80000000 as ::core::ffi::c_uint;
pub const STDIN_FILENO: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
pub const STDOUT_FILENO: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const STDERR_FILENO: ::core::ffi::c_int = 2 as ::core::ffi::c_int;
pub const X_OK: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const CLOCK_MONOTONIC: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const PR_SET_PDEATHSIG: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const SIZE_MAX: ::core::ffi::c_ulong = 18446744073709551615 as ::core::ffi::c_ulong;
#[inline]
unsafe extern "C" fn pbuf_reserve(mut b: *mut pbuf, mut extra: size_t) {
    if (*b).len.wrapping_add(extra) <= (*b).cap {
        return;
    }
    let mut cap: size_t = if (*b).cap != 0 { (*b).cap } else { 256 as size_t };
    while cap < (*b).len.wrapping_add(extra) {
        cap = cap.wrapping_mul(2 as size_t);
    }
    let mut p: *mut ::core::ffi::c_uchar = realloc(
        (*b).data as *mut ::core::ffi::c_void,
        cap,
    ) as *mut ::core::ffi::c_uchar;
    if p.is_null() {
        abort();
    }
    (*b).data = p;
    (*b).cap = cap;
}
#[inline]
unsafe extern "C" fn pbuf_append(
    mut b: *mut pbuf,
    mut data: *const ::core::ffi::c_void,
    mut len: size_t,
) {
    if len == 0 {
        return;
    }
    pbuf_reserve(b, len);
    memcpy((*b).data.offset((*b).len as isize) as *mut ::core::ffi::c_void, data, len);
    (*b).len = (*b).len.wrapping_add(len);
}
#[inline]
unsafe extern "C" fn pbuf_putc(mut b: *mut pbuf, mut c: ::core::ffi::c_int) {
    pbuf_reserve(b, 1 as size_t);
    let fresh0 = (*b).len;
    (*b).len = (*b).len.wrapping_add(1);
    *(*b).data.offset(fresh0 as isize) = c as ::core::ffi::c_uchar;
}
#[inline]
unsafe extern "C" fn pbuf_puts(mut b: *mut pbuf, mut s: *const ::core::ffi::c_char) {
    pbuf_append(b, s as *const ::core::ffi::c_void, strlen(s));
}
#[inline]
unsafe extern "C" fn pbuf_free(mut b: *mut pbuf) {
    free((*b).data as *mut ::core::ffi::c_void);
    (*b).data = ::core::ptr::null_mut::<::core::ffi::c_uchar>();
    (*b).cap = 0 as size_t;
    (*b).len = (*b).cap;
}
pub const MAX_RERUNS: ::core::ffi::c_int = 5 as ::core::ffi::c_int;
pub const MAX_UNRELEASED: ::core::ffi::c_int = 4 as ::core::ffi::c_int;
pub const INTERMEDIATE_INTERVAL_MS: ::core::ffi::c_int = 350 as ::core::ffi::c_int;
pub const WATCHDOG_MS: ::core::ffi::c_int = 20000 as ::core::ffi::c_int;
pub const MAX_STALLED_MS: ::core::ffi::c_longlong = 30000 as ::core::ffi::c_longlong;
pub const MAX_GENERATION_PAGES: ::core::ffi::c_int = 5000 as ::core::ffi::c_int;
pub const LOG_CAP: ::core::ffi::c_int = (8 as ::core::ffi::c_int)
    << 20 as ::core::ffi::c_int;
static mut cfg: C2RustUnnamed_11 = C2RustUnnamed_11 {
    root: [0; 4096],
    main_dir: [0; 4096],
    job: [0; 256],
    tex_name: [0; 256],
    out: [0; 4096],
    engine: [0; 4096],
};
static mut log_fd: ::core::ffi::c_int = -(1 as ::core::ffi::c_int);
unsafe extern "C" fn now_ms() -> ::core::ffi::c_longlong {
    let mut ts: timespec = timespec { tv_sec: 0, tv_nsec: 0 };
    clock_gettime(CLOCK_MONOTONIC, &raw mut ts);
    return ts.tv_sec as ::core::ffi::c_longlong * 1000 as ::core::ffi::c_longlong
        + (ts.tv_nsec / 1000000 as __syscall_slong_t) as ::core::ffi::c_longlong;
}
unsafe extern "C" fn emit(mut line: *mut pbuf) {
    pbuf_putc(line, '\n' as i32);
    let mut off: size_t = 0 as size_t;
    while off < (*line).len {
        let mut n: ssize_t = write(
            STDOUT_FILENO,
            (*line).data.offset(off as isize) as *const ::core::ffi::c_void,
            (*line).len.wrapping_sub(off),
        );
        if n < 0 as ssize_t {
            if *__errno_location() == EINTR {
                continue;
            }
            _exit(0 as ::core::ffi::c_int);
        } else {
            off = off.wrapping_add(n as size_t);
        }
    }
}
unsafe extern "C" fn emit_simple(
    mut event: *const ::core::ffi::c_char,
    mut code: *const ::core::ffi::c_char,
    mut message: *const ::core::ffi::c_char,
) {
    let mut b: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    pbuf_printf(
        &raw mut b,
        b"{\"event\":\"%s\"\0" as *const u8 as *const ::core::ffi::c_char,
        event,
    );
    if !code.is_null() {
        pbuf_printf(
            &raw mut b,
            b",\"code\":\"%s\"\0" as *const u8 as *const ::core::ffi::c_char,
            code,
        );
    }
    if !message.is_null() {
        pbuf_puts(
            &raw mut b,
            b",\"message\":\0" as *const u8 as *const ::core::ffi::c_char,
        );
        json_write_string(&raw mut b, message, strlen(message));
    }
    pbuf_putc(&raw mut b, '}' as i32);
    emit(&raw mut b);
    pbuf_free(&raw mut b);
}
static mut engine: *mut tex_engine = ::core::ptr::null::<tex_engine>()
    as *mut tex_engine;
static mut res_cache: *mut res_entry = ::core::ptr::null::<res_entry>()
    as *mut res_entry;
unsafe extern "C" fn stat_equal(mut a: *const stat, mut b: *const stat) -> bool {
    return (*a).st_ino == (*b).st_ino && (*a).st_dev == (*b).st_dev
        && (*a).st_size == (*b).st_size && (*a).st_mtim.tv_sec == (*b).st_mtim.tv_sec
        && (*a).st_mtim.tv_nsec == (*b).st_mtim.tv_nsec;
}
static mut exts_font: [*const ::core::ffi::c_char; 8] = [
    b"\0" as *const u8 as *const ::core::ffi::c_char,
    b".otf\0" as *const u8 as *const ::core::ffi::c_char,
    b".ttf\0" as *const u8 as *const ::core::ffi::c_char,
    b".ttc\0" as *const u8 as *const ::core::ffi::c_char,
    b".OTF\0" as *const u8 as *const ::core::ffi::c_char,
    b".TTF\0" as *const u8 as *const ::core::ffi::c_char,
    b".pfb\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
static mut exts_tfm: [*const ::core::ffi::c_char; 3] = [
    b".tfm\0" as *const u8 as *const ::core::ffi::c_char,
    b"\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
static mut exts_vf: [*const ::core::ffi::c_char; 2] = [
    b".vf\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
static mut exts_enc: [*const ::core::ffi::c_char; 3] = [
    b"\0" as *const u8 as *const ::core::ffi::c_char,
    b".enc\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
static mut exts_plain: [*const ::core::ffi::c_char; 2] = [
    b"\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
static mut exts_type1: [*const ::core::ffi::c_char; 4] = [
    b"\0" as *const u8 as *const ::core::ffi::c_char,
    b".pfb\0" as *const u8 as *const ::core::ffi::c_char,
    b".pfa\0" as *const u8 as *const ::core::ffi::c_char,
    ::core::ptr::null::<::core::ffi::c_char>(),
];
unsafe extern "C" fn find_on_disk(
    mut name: *const ::core::ffi::c_char,
    mut exts: *const *const ::core::ffi::c_char,
    mut buf: *mut ::core::ffi::c_char,
    mut kind: xdv_res_kind,
) -> *const ::core::ffi::c_char {
    let mut st: stat = stat {
        st_dev: 0,
        st_ino: 0,
        st_nlink: 0,
        st_mode: 0,
        st_uid: 0,
        st_gid: 0,
        __pad0: 0,
        st_rdev: 0,
        st_size: 0,
        st_blksize: 0,
        st_blocks: 0,
        st_atim: timespec { tv_sec: 0, tv_nsec: 0 },
        st_mtim: timespec { tv_sec: 0, tv_nsec: 0 },
        st_ctim: timespec { tv_sec: 0, tv_nsec: 0 },
        __glibc_reserved: [0; 3],
    };
    if kind as ::core::ffi::c_uint
        == RES_IMAGE as ::core::ffi::c_int as ::core::ffi::c_uint
        && *name.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int != '/' as i32
    {
        let base_bytes = std::ffi::CStr::from_ptr(name).to_bytes();
        let mut i_pre: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
        while !(*exts.offset(i_pre as isize)).is_null() {
            let ext_bytes = std::ffi::CStr::from_ptr(*exts.offset(i_pre as isize)).to_bytes();
            let candidate = [base_bytes, ext_bytes].concat();
            if let Ok(c_cand) = std::ffi::CString::new(candidate) {
                if let Some(found) = crate::xetex_common_texlive_provider::texlive_user_file_before_cwd(
                    &c_cand,
                    Some("tex"),
                ) {
                    use std::os::unix::ffi::OsStrExt;
                    if std::path::Path::new(std::ffi::OsStr::from_bytes(found.as_bytes())).is_file() {
                        let written = snprintf(
                            buf as *mut ::core::ffi::c_char,
                            PATH_MAX as size_t,
                            b"%s\0" as *const u8 as *const ::core::ffi::c_char,
                            found.as_ptr(),
                        );
                        if pitex_preview_engine::c_printf_fits(written, PATH_MAX as usize) {
                            return buf as *const ::core::ffi::c_char;
                        }
                    }
                }
            }
            i_pre += 1;
        }
    }
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while !(*exts.offset(i as isize)).is_null() {
        if !(snprintf(
            buf as *mut ::core::ffi::c_char,
            PATH_MAX as size_t,
            b"%s%s\0" as *const u8 as *const ::core::ffi::c_char,
            name,
            *exts.offset(i as isize),
        ) >= PATH_MAX)
        {
            if stat(buf as *const ::core::ffi::c_char, &raw mut st)
                == 0 as ::core::ffi::c_int
                && st.st_mode & __S_IFMT as __mode_t == 0o100000 as __mode_t
            {
                return buf as *const ::core::ffi::c_char;
            }
        }
        i += 1;
    }
    // kpathsea then ignores the letter case of the file name.
    let mut i_1: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while !(*exts.offset(i_1 as isize)).is_null() {
        let ext_bytes = std::ffi::CStr::from_ptr(*exts.offset(i_1 as isize)).to_bytes();
        let candidate = [std::ffi::CStr::from_ptr(name).to_bytes(), ext_bytes].concat();
        if let Some(found) = std::ffi::CString::new(candidate)
            .ok()
            .and_then(|name| crate::xetex_common_texlive_provider::texlive_other_case(&name))
        {
            let written = snprintf(
                buf as *mut ::core::ffi::c_char,
                PATH_MAX as size_t,
                b"%s\0" as *const u8 as *const ::core::ffi::c_char,
                found.as_ptr(),
            );
            if pitex_preview_engine::c_printf_fits(written, PATH_MAX as usize) {
                return buf as *const ::core::ffi::c_char;
            }
        }
        i_1 += 1;
    }
    if *name.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int == '/' as i32
    {
        return ::core::ptr::null::<::core::ffi::c_char>();
    }
    let mut i_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while !(*exts.offset(i_0 as isize)).is_null() {
        let mut tmp: [::core::ffi::c_char; 4096] = [0; 4096];
        if !(snprintf(
            &raw mut tmp as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
            b"%s%s\0" as *const u8 as *const ::core::ffi::c_char,
            name,
            *exts.offset(i_0 as isize),
        ) >= ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as ::core::ffi::c_int)
        {
            let tmp_cstr = std::ffi::CStr::from_ptr(&raw const tmp as *const ::core::ffi::c_char);
            let found = crate::xetex_common_texlive_provider::texlive_search(tmp_cstr)
                .or_else(|| {
                    (kind as ::core::ffi::c_uint
                        == RES_IMAGE as ::core::ffi::c_int as ::core::ffi::c_uint)
                        .then(|| crate::xetex_common_texlive_provider::texlive_search_tex(tmp_cstr))
                        .flatten()
                });
            let mut p: *const ::core::ffi::c_char = found
                .as_ref()
                .map_or(::core::ptr::null(), |found| found.as_ptr());
            if !p.is_null() && stat(p, &raw mut st) == 0 as ::core::ffi::c_int
                && st.st_mode & __S_IFMT as __mode_t == 0o100000 as __mode_t
            {
                snprintf(
                    buf as *mut ::core::ffi::c_char,
                    PATH_MAX as size_t,
                    b"%s\0" as *const u8 as *const ::core::ffi::c_char,
                    p,
                );
                return buf as *const ::core::ffi::c_char;
            }
        }
        i_0 += 1;
    }
    return ::core::ptr::null::<::core::ffi::c_char>();
}
unsafe extern "C" fn resolve(
    mut env: *mut ::core::ffi::c_void,
    mut name: *const ::core::ffi::c_char,
    mut kind: xdv_res_kind,
) -> *mut tbuf {
    if !engine.is_null()
        && (kind as ::core::ffi::c_uint
            == RES_IMAGE as ::core::ffi::c_int as ::core::ffi::c_uint
            || kind as ::core::ffi::c_uint
                == RES_NATIVE_FONT as ::core::ffi::c_int as ::core::ffi::c_uint)
    {
        let other = crate::xetex_common_texlive_provider::texlive_other_case(std::ffi::CStr::from_ptr(name));
        for name in [Some(name), other.as_ref().map(|other| other.as_ptr())].into_iter().flatten() {
            let mut e: *mut fileentry_t = filesystem_lookup(txp_engine_fs(engine), name);
            if !e.is_null() {
                let mut d: *mut tbuf = if !(*e).edit_data.is_null() {
                    (*e).edit_data
                } else {
                    (*e).fs_data
                };
                if !d.is_null() {
                    return tbuf_keep(d);
                }
            }
        }
    }
    let mut exts: *const *const ::core::ffi::c_char = &raw const exts_plain
        as *const *const ::core::ffi::c_char;
    match kind as ::core::ffi::c_uint {
        0 => {
            exts = &raw const exts_font as *const *const ::core::ffi::c_char;
        }
        1 => {
            exts = &raw const exts_tfm as *const *const ::core::ffi::c_char;
        }
        2 => {
            exts = &raw const exts_vf as *const *const ::core::ffi::c_char;
        }
        3 => {
            exts = &raw const exts_enc as *const *const ::core::ffi::c_char;
        }
        5 => {
            exts = &raw const exts_type1 as *const *const ::core::ffi::c_char;
        }
        _ => {}
    }
    let mut r: *mut res_entry = ::core::ptr::null_mut::<res_entry>();
    r = res_cache;
    while !r.is_null() {
        if (*r).kind == kind as ::core::ffi::c_int
            && strcmp((*r).name, name) == 0 as ::core::ffi::c_int
        {
            break;
        }
        r = (*r).next as *mut res_entry;
    }
    let cache_data = kind != RES_NATIVE_FONT && kind != RES_TYPE1;
    if !r.is_null() && !(*r).path.is_null() {
        let mut st: stat = stat {
            st_dev: 0,
            st_ino: 0,
            st_nlink: 0,
            st_mode: 0,
            st_uid: 0,
            st_gid: 0,
            __pad0: 0,
            st_rdev: 0,
            st_size: 0,
            st_blksize: 0,
            st_blocks: 0,
            st_atim: timespec { tv_sec: 0, tv_nsec: 0 },
            st_mtim: timespec { tv_sec: 0, tv_nsec: 0 },
            st_ctim: timespec { tv_sec: 0, tv_nsec: 0 },
            __glibc_reserved: [0; 3],
        };
        if stat((*r).path, &raw mut st) == 0 as ::core::ffi::c_int
            && stat_equal(&raw mut st, &raw mut (*r).st) as ::core::ffi::c_int != 0
        {
            if !(*r).data.is_null() {
                return tbuf_keep((*r).data);
            }
            if !cache_data {
                let data = tbuf_read_file((*r).path);
                if !data.is_null() {
                    return data;
                }
            }
        }
    }
    let mut buf: [::core::ffi::c_char; 4096] = [0; 4096];
    let mut path: *const ::core::ffi::c_char = find_on_disk(
        name,
        exts,
        &raw mut buf as *mut ::core::ffi::c_char,
        kind,
    );
    let mut data: *mut tbuf = if !path.is_null() {
        tbuf_read_file(path)
    } else {
        ::core::ptr::null_mut::<tbuf>()
    };
    if r.is_null() {
        r = calloc(1 as size_t, ::core::mem::size_of::<res_entry>() as size_t)
            as *mut res_entry;
        if r.is_null() {
            abort();
        }
        (*r).name = strdup(name);
        (*r).kind = kind as ::core::ffi::c_int;
        (*r).next = res_cache as *mut res_entry;
        res_cache = r;
    }
    free((*r).path as *mut ::core::ffi::c_void);
    tbuf_drop((*r).data);
    (*r).path = ::core::ptr::null_mut::<::core::ffi::c_char>();
    (*r).data = ::core::ptr::null_mut::<tbuf>();
    if !data.is_null() {
        (*r).path = strdup(path);
        stat(path, &raw mut (*r).st);
        if cache_data {
            (*r).data = data;
            return tbuf_keep(data);
        }
        return data;
    }
    return ::core::ptr::null_mut::<tbuf>();
}
/// The pictures the last conversion read, to notice one that a script wrote again.
static mut PICTURES: std::collections::BTreeMap<std::ffi::CString, *mut tbuf> =
    std::collections::BTreeMap::new();
unsafe extern "C" fn resolve_for_writer(
    env: *mut ::core::ffi::c_void,
    name: *const ::core::ffi::c_char,
    kind: xdv_res_kind,
) -> *mut tbuf {
    let data = resolve(env, name, kind);
    if kind == RES_IMAGE {
        // Kept, so that a later file cannot reuse this one's address.
        if let Some(previous) = (*(&raw mut PICTURES)).insert(std::ffi::CStr::from_ptr(name).to_owned(), tbuf_keep(data)) {
            tbuf_drop(previous);
        }
    }
    data
}
unsafe fn forget_pictures() {
    for data in std::mem::take(&mut *(&raw mut PICTURES)).into_values() {
        tbuf_drop(data);
    }
}
unsafe fn pictures_changed() -> bool {
    (*(&raw const PICTURES)).iter().any(|(name, converted)| {
        let data = resolve(NULL, name.as_ptr(), RES_IMAGE);
        tbuf_drop(data);
        data != *converted
    })
}
unsafe extern "C" fn snapshot_clear(mut s: *mut snapshot) {
    tbuf_drop((*s).xdv);
    tbuf_drop((*s).synctex);
    tbuf_drop((*s).log);
    xdv_index_free((*s).index);
    memset(
        s as *mut ::core::ffi::c_void,
        0 as ::core::ffi::c_int,
        ::core::mem::size_of::<snapshot>() as size_t,
    );
}
unsafe extern "C" fn copy_or_empty(mut b: *mut tbuf) -> *mut tbuf {
    return if !b.is_null() {
        tbuf_from_copy((*b).data as *const ::core::ffi::c_void, (*b).len)
    } else {
        tbuf_new(16 as size_t)
    };
}
unsafe extern "C" fn snapshot_take(mut s: *mut snapshot) {
    snapshot_clear(s);
    (*s).xdv = copy_or_empty(txp_engine_document(engine));
    (*s).synctex = copy_or_empty(txp_engine_synctex(engine));
    (*s).log = copy_or_empty(txp_engine_log(engine));
    if !AUX_WARNINGS.is_empty() || !AUX_UNSERVED_WARNINGS.is_empty() {
        let mut bytes = std::slice::from_raw_parts((*(*s).log).data, (*(*s).log).len).to_vec();
        for warning in AUX_WARNINGS.iter().chain(AUX_UNSERVED_WARNINGS.iter()) { bytes.extend_from_slice(format!("\nPitex embedded auxiliary warning: {warning}\n").as_bytes()); }
        tbuf_drop((*s).log);
        (*s).log = tbuf_from_copy(bytes.as_ptr().cast(), bytes.len());
    }
    (*s).index = xdv_index_new();
    xdv_index_update((*s).index, (*(*s).xdv).data, (*(*s).xdv).len);
}
static mut last_complete: snapshot = snapshot {
    xdv: ::core::ptr::null::<tbuf>() as *mut tbuf,
    synctex: ::core::ptr::null::<tbuf>() as *mut tbuf,
    log: ::core::ptr::null::<tbuf>() as *mut tbuf,
    index: ::core::ptr::null::<xdv_index>() as *mut xdv_index,
};
static mut pending: snapshot = snapshot {
    xdv: ::core::ptr::null::<tbuf>() as *mut tbuf,
    synctex: ::core::ptr::null::<tbuf>() as *mut tbuf,
    log: ::core::ptr::null::<tbuf>() as *mut tbuf,
    index: ::core::ptr::null::<xdv_index>() as *mut xdv_index,
};
static mut pending_valid: bool = false;
static mut pending_complete: bool = false;
static mut pending_generation: ::core::ffi::c_longlong = 0;
static mut writer: *mut xdv2pdf = ::core::ptr::null::<xdv2pdf>() as *mut xdv2pdf;
static mut publish_seq: ::core::ffi::c_int = 0;
static mut force_publish: bool = false;
static mut current_seq: ::core::ffi::c_int = 0;
static mut generation: ::core::ffi::c_longlong = 0;
static mut generation_start_ms: ::core::ffi::c_longlong = 0;
static mut page_progress: crate::embedded_aux::PageProgress = crate::embedded_aux::PageProgress::new();
static mut last_publish_ms: ::core::ffi::c_longlong = 0;
static mut last_publish_cost_ms: ::core::ffi::c_longlong = 0;
static mut published_pages_this_pass: ::core::ffi::c_int = 0;
static mut rerun_count: ::core::ffi::c_int = 0;
static mut was_running: bool = false;
static mut crash_retried: bool = false;
static mut watchdog_killed: bool = false;
static mut watchdog_reason: Option<crate::embedded_aux::GenerationBudgetExceeded> = None;
static mut artifacts: [artifact; 4] = [artifact { seq: 0, used: false }; 4];
unsafe extern "C" fn unreleased_count() -> ::core::ffi::c_int {
    let mut n: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < MAX_UNRELEASED {
        n += artifacts[i as usize].used as ::core::ffi::c_int;
        i += 1;
    }
    return n;
}
unsafe extern "C" fn contains(
    mut b: *const tbuf,
    mut needle: *const ::core::ffi::c_char,
) -> bool {
    if b.is_null() {
        return false_0 != 0;
    }
    let mut n: size_t = strlen(needle);
    let mut i: size_t = 0 as size_t;
    while i.wrapping_add(n) <= (*b).len {
        if *(*b).data.offset(i as isize) as ::core::ffi::c_int
            == *needle.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_uchar
                as ::core::ffi::c_int
            && memcmp(
                (*b).data.offset(i as isize) as *const ::core::ffi::c_void,
                needle as *const ::core::ffi::c_void,
                n,
            ) == 0 as ::core::ffi::c_int
        {
            return true_0 != 0;
        }
        i = i.wrapping_add(1);
    }
    return false_0 != 0;
}
unsafe extern "C" fn log_errors(
    mut log: *const tbuf,
    mut first: *mut ::core::ffi::c_char,
    mut cap: size_t,
) -> ::core::ffi::c_int {
    let mut count: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    *first.offset(0 as ::core::ffi::c_int as isize) = 0 as ::core::ffi::c_char;
    if log.is_null() {
        return 0 as ::core::ffi::c_int;
    }
    let mut s: *const ::core::ffi::c_char = (*log).data as *const ::core::ffi::c_char;
    let mut end: *const ::core::ffi::c_char = s.offset((*log).len as isize);
    let mut line: *const ::core::ffi::c_char = s;
    while line < end {
        let mut nl: *const ::core::ffi::c_char = memchr(
            line as *const ::core::ffi::c_void,
            '\n' as i32,
            end.offset_from(line) as ::core::ffi::c_long as size_t,
        ) as *const ::core::ffi::c_char;
        if nl.is_null() {
            nl = end;
        }
        if nl.offset_from(line) as ::core::ffi::c_long >= 2 as ::core::ffi::c_long
            && *line.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                == '!' as i32
            && *line.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                == ' ' as i32
        {
            if count == 0 as ::core::ffi::c_int {
                let mut n: ::core::ffi::c_int = (nl.offset_from(line)
                    as ::core::ffi::c_long - 2 as ::core::ffi::c_long)
                    as ::core::ffi::c_int;
                if n > cap as ::core::ffi::c_int - 32 as ::core::ffi::c_int {
                    n = cap as ::core::ffi::c_int - 32 as ::core::ffi::c_int;
                }
                snprintf(
                    first,
                    cap,
                    b"%.*s\0" as *const u8 as *const ::core::ffi::c_char,
                    n,
                    line.offset(2 as ::core::ffi::c_int as isize),
                );
                let rest = crate::preview_diagnostics::message_continuation(
                    std::slice::from_raw_parts(nl.cast::<u8>(), end.offset_from(nl) as usize),
                );
                let used = strlen(first);
                if used + 32 < cap {
                    snprintf(
                        first.offset(used as isize),
                        cap - used - 32,
                        b"%.*s\0" as *const u8 as *const ::core::ffi::c_char,
                        rest.len() as ::core::ffi::c_int,
                        rest.as_ptr().cast::<::core::ffi::c_char>(),
                    );
                }
                let mut q: *const ::core::ffi::c_char = nl;
                let mut k: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
                while k < 12 as ::core::ffi::c_int && q < end {
                    let mut qn: *const ::core::ffi::c_char = memchr(
                        q.offset(1 as ::core::ffi::c_int as isize)
                            as *const ::core::ffi::c_void,
                        '\n' as i32,
                        (end.offset_from(q) as ::core::ffi::c_long
                            - 1 as ::core::ffi::c_long) as size_t,
                    ) as *const ::core::ffi::c_char;
                    if qn.is_null() {
                        qn = end;
                    }
                    let mut ql: *const ::core::ffi::c_char = q
                        .offset(1 as ::core::ffi::c_int as isize);
                    if qn.offset_from(ql) as ::core::ffi::c_long
                        > 2 as ::core::ffi::c_long
                        && *ql.offset(0 as ::core::ffi::c_int as isize)
                            as ::core::ffi::c_int == 'l' as i32
                        && *ql.offset(1 as ::core::ffi::c_int as isize)
                            as ::core::ffi::c_int == '.' as i32
                        && *ql.offset(2 as ::core::ffi::c_int as isize)
                            as ::core::ffi::c_int >= '0' as i32
                        && *ql.offset(2 as ::core::ffi::c_int as isize)
                            as ::core::ffi::c_int <= '9' as i32
                    {
                        let mut used: size_t = strlen(first);
                        snprintf(
                            first.offset(used as isize),
                            cap.wrapping_sub(used),
                            b" (line %ld)\0" as *const u8 as *const ::core::ffi::c_char,
                            strtol(
                                ql.offset(2 as ::core::ffi::c_int as isize),
                                ::core::ptr::null_mut::<*mut ::core::ffi::c_char>(),
                                10 as ::core::ffi::c_int,
                            ),
                        );
                        break;
                    } else {
                        q = qn;
                        k += 1;
                    }
                }
            }
            count += 1;
        }
        line = nl.offset(1 as ::core::ffi::c_int as isize);
    }
    return count;
}
unsafe extern "C" fn write_synctex(
    mut f: *mut FILE,
    mut sx: *const tbuf,
    mut pages: ::core::ffi::c_int,
) {
    if sx.is_null() || (*sx).len == 0 as size_t {
        return;
    }
    let mut s: *const ::core::ffi::c_char = (*sx).data as *const ::core::ffi::c_char;
    let mut end: *const ::core::ffi::c_char = s.offset((*sx).len as isize);
    let mut cut: *const ::core::ffi::c_char = end;
    let mut sheet_at: *const ::core::ffi::c_char = ::core::ptr::null::<
        ::core::ffi::c_char,
    >();
    let mut post_at: *const ::core::ffi::c_char = ::core::ptr::null::<
        ::core::ffi::c_char,
    >();
    let mut sheets_done: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    let mut line: *const ::core::ffi::c_char = s;
    while line < end {
        let mut nl: *const ::core::ffi::c_char = memchr(
            line as *const ::core::ffi::c_void,
            '\n' as i32,
            end.offset_from(line) as ::core::ffi::c_long as size_t,
        ) as *const ::core::ffi::c_char;
        if nl.is_null() {
            cut = if !sheet_at.is_null() && sheet_at < line { sheet_at } else { line };
            break;
        } else {
            let mut n: size_t = nl.offset_from(line) as ::core::ffi::c_long as size_t;
            if n >= 10 as size_t
                && memcmp(
                    line as *const ::core::ffi::c_void,
                    b"Postamble:\0" as *const u8 as *const ::core::ffi::c_char
                        as *const ::core::ffi::c_void,
                    10 as size_t,
                ) == 0 as ::core::ffi::c_int
            {
                post_at = line;
            }
            if n > 1 as size_t
                && *line.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                    == '{' as i32
            {
                sheet_at = line;
            } else if n > 0 as size_t
                && *line.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                    == '}' as i32
            {
                let mut num: ::core::ffi::c_uint = 0 as ::core::ffi::c_uint;
                let mut numok: bool = false_0 != 0;
                let mut i: size_t = 1 as size_t;
                while i < n
                    && *line.offset(i as isize) as ::core::ffi::c_int >= '0' as i32
                    && *line.offset(i as isize) as ::core::ffi::c_int <= '9' as i32
                {
                    num = num
                        .wrapping_mul(10 as ::core::ffi::c_uint)
                        .wrapping_add(
                            (*line.offset(i as isize) as ::core::ffi::c_int - '0' as i32)
                                as ::core::ffi::c_uint,
                        );
                    numok = true_0 != 0;
                    i = i.wrapping_add(1);
                }
                if numok as ::core::ffi::c_int != 0 && num as ::core::ffi::c_int <= pages
                {
                    sheets_done += 1;
                    sheet_at = ::core::ptr::null::<::core::ffi::c_char>();
                } else {
                    cut = if !sheet_at.is_null() && sheet_at < line {
                        sheet_at
                    } else {
                        line
                    };
                    break;
                }
            }
            line = nl.offset(1 as ::core::ffi::c_int as isize);
        }
    }
    if !sheet_at.is_null() && sheet_at < cut {
        cut = sheet_at;
    }
    let post_emitted: bool = !post_at.is_null() && post_at < cut;
    let mut line_0: *const ::core::ffi::c_char = s;
    while line_0 < cut {
        let mut nl_0: *const ::core::ffi::c_char = memchr(
            line_0 as *const ::core::ffi::c_void,
            '\n' as i32,
            cut.offset_from(line_0) as ::core::ffi::c_long as size_t,
        ) as *const ::core::ffi::c_char;
        let mut n_0: size_t = (if !nl_0.is_null() { nl_0 } else { cut })
            .offset_from(line_0) as ::core::ffi::c_long as size_t;
        if n_0 > 6 as size_t
            && memcmp(
                line_0 as *const ::core::ffi::c_void,
                b"Input:\0" as *const u8 as *const ::core::ffi::c_char
                    as *const ::core::ffi::c_void,
                6 as size_t,
            ) == 0 as ::core::ffi::c_int
        {
            let mut colon: *const ::core::ffi::c_char = memchr(
                line_0.offset(6 as ::core::ffi::c_int as isize)
                    as *const ::core::ffi::c_void,
                ':' as i32,
                n_0.wrapping_sub(6 as size_t),
            ) as *const ::core::ffi::c_char;
            if !colon.is_null()
                && colon.offset(1 as ::core::ffi::c_int as isize)
                    < line_0.offset(n_0 as isize)
                && *colon.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                    != '/' as i32
            {
                let mut path: *const ::core::ffi::c_char = colon
                    .offset(1 as ::core::ffi::c_int as isize);
                if path.offset(2 as ::core::ffi::c_int as isize)
                    <= line_0.offset(n_0 as isize)
                    && *path.offset(0 as ::core::ffi::c_int as isize)
                        as ::core::ffi::c_int == '.' as i32
                    && *path.offset(1 as ::core::ffi::c_int as isize)
                        as ::core::ffi::c_int == '/' as i32
                {
                    path = path.offset(2 as ::core::ffi::c_int as isize);
                }
                // The file that TeX read, not the name it asked for.
                let mut length = line_0.offset(n_0 as isize).offset_from(path) as usize;
                let asked = std::slice::from_raw_parts(path as *const u8, length);
                let other = std::ffi::CString::new(asked)
                    .ok()
                    .and_then(|name| crate::xetex_common_texlive_provider::texlive_other_case(&name));
                if let Some(ref other) = other {
                    path = other.as_ptr();
                    length = other.as_bytes().len();
                }
                fwrite(
                    line_0 as *const ::core::ffi::c_void,
                    1 as size_t,
                    colon.offset(1 as ::core::ffi::c_int as isize).offset_from(line_0)
                        as ::core::ffi::c_long as size_t,
                    f,
                );
                fprintf(
                    f,
                    b"%s/%.*s\n\0" as *const u8 as *const ::core::ffi::c_char,
                    &raw mut cfg.main_dir as *mut ::core::ffi::c_char,
                    length as ::core::ffi::c_int,
                    path,
                );
                line_0 = line_0.offset(n_0.wrapping_add(1 as size_t) as isize);
                continue;
            }
        }
        fwrite(line_0 as *const ::core::ffi::c_void, 1 as size_t, n_0, f);
        fputc('\n' as i32, f);
        line_0 = line_0.offset(n_0.wrapping_add(1 as size_t) as isize);
    }
    if !post_emitted {
        fprintf(
            f,
            b"Postamble:\nCount:%d\nPost scriptum:\n\0" as *const u8
                as *const ::core::ffi::c_char,
            sheets_done,
        );
    }
}
unsafe extern "C" fn write_file(
    mut dir: *const ::core::ffi::c_char,
    mut name: *const ::core::ffi::c_char,
    mut data: *const ::core::ffi::c_void,
    mut len: size_t,
) -> bool {
    let mut path: [::core::ffi::c_char; 4096] = [0; 4096];
    snprintf(
        &raw mut path as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/%s\0" as *const u8 as *const ::core::ffi::c_char,
        dir,
        name,
    );
    let mut fd: ::core::ffi::c_int = open(
        &raw mut path as *mut ::core::ffi::c_char,
        O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC,
        0o600 as ::core::ffi::c_int,
    );
    if fd < 0 as ::core::ffi::c_int {
        return false_0 != 0;
    }
    let mut p: *const ::core::ffi::c_uchar = data as *const ::core::ffi::c_uchar;
    while len > 0 as size_t {
        let mut n: ssize_t = write(fd, p as *const ::core::ffi::c_void, len);
        if n < 0 as ssize_t {
            if *__errno_location() == EINTR {
                continue;
            }
            close(fd);
            return false_0 != 0;
        } else {
            p = p.offset(n as isize);
            len = len.wrapping_sub(n as size_t);
        }
    }
    return close(fd) == 0 as ::core::ffi::c_int;
}
unsafe extern "C" fn remove_dir(mut dir: *const ::core::ffi::c_char) {
    if dir.is_null() {
        return;
    }
    let _ = pitex_preview_engine::remove_c_directory(::std::ffi::CStr::from_ptr(dir).to_bytes());
}
unsafe extern "C" fn cap_log_file() {
    let mut st: stat = stat {
        st_dev: 0,
        st_ino: 0,
        st_nlink: 0,
        st_mode: 0,
        st_uid: 0,
        st_gid: 0,
        __pad0: 0,
        st_rdev: 0,
        st_size: 0,
        st_blksize: 0,
        st_blocks: 0,
        st_atim: timespec { tv_sec: 0, tv_nsec: 0 },
        st_mtim: timespec { tv_sec: 0, tv_nsec: 0 },
        st_ctim: timespec { tv_sec: 0, tv_nsec: 0 },
        __glibc_reserved: [0; 3],
    };
    if log_fd >= 0 as ::core::ffi::c_int
        && fstat(log_fd, &raw mut st) == 0 as ::core::ffi::c_int
        && st.st_size > LOG_CAP as __off_t
    {
        ftruncate(log_fd, 0 as __off_t) != 0 as ::core::ffi::c_int;
    }
}
unsafe extern "C" fn publish(
    mut cur: *const snapshot,
    mut complete: bool,
    mut gen: ::core::ffi::c_longlong,
) -> bool {
    if unreleased_count() >= MAX_UNRELEASED {
        return false_0 != 0;
    }
    let mut slot: ::core::ffi::c_int = -(1 as ::core::ffi::c_int);
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < MAX_UNRELEASED {
        if !artifacts[i as usize].used {
            slot = i;
            break;
        } else {
            i += 1;
        }
    }
    let mut t0: ::core::ffi::c_longlong = now_ms();
    let mut ncur: ::core::ffi::c_int = xdv_index_page_count((*cur).index);
    let mut ranges: [xdv_range; 2] = [xdv_range {
        data: ::core::ptr::null::<::core::ffi::c_uchar>(),
        len: 0,
        index: ::core::ptr::null::<xdv_index>(),
        first: 0,
        count: 0,
    }; 2];
    let mut nranges: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    if ncur > 0 as ::core::ffi::c_int {
        let fresh1 = nranges;
        nranges = nranges + 1;
        ranges[fresh1 as usize] = xdv_range {
            data: (*(*cur).xdv).data,
            len: (*(*cur).xdv).len,
            index: (*cur).index,
            first: 0 as ::core::ffi::c_int,
            count: ncur,
        };
    }
    let mut total: ::core::ffi::c_int = ncur;
    if !complete && !last_complete.index.is_null()
        && cur != &raw mut last_complete as *const snapshot
    {
        let mut nold: ::core::ffi::c_int = xdv_index_page_count(last_complete.index);
        if nold > ncur {
            let fresh2 = nranges;
            nranges = nranges + 1;
            ranges[fresh2 as usize] = xdv_range {
                data: (*last_complete.xdv).data,
                len: (*last_complete.xdv).len,
                index: last_complete.index,
                first: ncur,
                count: nold - ncur,
            };
            total = nold;
        }
    }
    if total == 0 as ::core::ffi::c_int {
        return true_0 != 0;
    }
    let with_synctex: bool = total == ncur && !(*cur).synctex.is_null()
        && (*(*cur).synctex).len != 0;
    let mut pdf: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    let mut warnings: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    forget_pictures();
    let mut err: ::core::ffi::c_int = xdv2pdf_write(
        writer,
        &raw mut ranges as *mut xdv_range,
        nranges,
        &raw mut pdf,
        &raw mut warnings,
    );
    // TeX waited for this conversion, which can take longer than TeX may stall.
    page_progress.leave_out((now_ms() - t0) as i64);
    if warnings.len != 0 {
        fprintf(
            stderr,
            b"[pdf] warnings:\n%.*s\0" as *const u8 as *const ::core::ffi::c_char,
            warnings.len as ::core::ffi::c_int,
            warnings.data as *mut ::core::ffi::c_char,
        );
    }
    if err == 2 {
        let mut event = pbuf { data: std::ptr::null_mut(), len: 0, cap: 0 };
        pbuf_printf(&raw mut event, b"{\"event\":\"draft\",\"generation\":%lld}\0".as_ptr().cast(), gen);
        emit(&raw mut event);
        pbuf_free(&raw mut event);
        pbuf_free(&raw mut pdf);
        pbuf_free(&raw mut warnings);
        force_publish = true;
        return true;
    }
    if err != 0 {
        let mut msg: [::core::ffi::c_char; 256] = [0; 256];
        snprintf(
            &raw mut msg as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 256]>() as size_t,
            b"PDF conversion failed (%d)\0" as *const u8 as *const ::core::ffi::c_char,
            err,
        );
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"pdf\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut msg as *mut ::core::ffi::c_char,
        );
        pbuf_free(&raw mut pdf);
        pbuf_free(&raw mut warnings);
        return true_0 != 0;
    }
    let log_bytes: &[u8] = if !(*cur).log.is_null() && (*(*cur).log).len != 0 {
        std::slice::from_raw_parts((*(*cur).log).data, (*(*cur).log).len)
    } else {
        b""
    };
    let pdf_bytes: &[u8] = if pdf.data.is_null() || pdf.len == 0 {
        b""
    } else {
        std::slice::from_raw_parts(pdf.data, pdf.len)
    };
    let sync_input = if with_synctex && !(*(*cur).synctex).data.is_null() {
        Some((
            std::slice::from_raw_parts((*(*cur).synctex).data, (*(*cur).synctex).len),
            ncur,
        ))
    } else {
        None
    };
    let stamp = crate::publish_dedup::stamp(pdf_bytes, log_bytes, sync_input);
    let kept_copy = crate::publish_dedup::kept()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    let alive = kept_copy
        .as_ref()
        .map(|kept| {
            let mut i = 0;
            while i < MAX_UNRELEASED {
                if artifacts[i as usize].used && artifacts[i as usize].seq == kept.seq {
                    return true;
                }
                i += 1;
            }
            false
        })
        .unwrap_or(false);
    let plan = crate::publish_dedup::plan(stamp, complete, alive, kept_copy.as_ref());
    let publish_anyway = force_publish && complete;
    let (pdf_reuse, log_reuse, sync_reuse) = match plan {
        crate::publish_dedup::Plan::Unchanged { idle_seq } if !publish_anyway => {
            if let Some(idle_seq) = idle_seq {
                current_seq = idle_seq;
                let mut b: pbuf = pbuf {
                    data: std::ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                pbuf_printf(
                    &raw mut b,
                    b"{\"event\":\"idle\",\"generation\":%lld,\"seq\":%d,\"bytes_written\":0}\0"
                        as *const u8 as *const ::core::ffi::c_char,
                    gen,
                    idle_seq,
                );
                emit(&raw mut b);
                pbuf_free(&raw mut b);
            }
            last_publish_ms = now_ms();
            last_publish_cost_ms = last_publish_ms - t0;
            pbuf_free(&raw mut pdf);
            pbuf_free(&raw mut warnings);
            return true_0 != 0;
        }
        crate::publish_dedup::Plan::Unchanged { .. } => {
            let kept = kept_copy.as_ref().expect("an unchanged plan has a kept publication");
            (
                Some(kept.pdf.clone()),
                Some(kept.log.clone()),
                kept.stamp.has_sync.then(|| kept.sync.clone()),
            )
        }
        crate::publish_dedup::Plan::Store {
            pdf_reuse,
            log_reuse,
            sync_reuse,
        } => (
            pdf_reuse.map(std::path::Path::to_path_buf),
            log_reuse.map(std::path::Path::to_path_buf),
            sync_reuse.map(std::path::Path::to_path_buf),
        ),
    };
    let mut bytes_written: u64 = 0;
    publish_seq += 1;
    let mut seq: ::core::ffi::c_int = publish_seq;
    let mut tmp: [::core::ffi::c_char; 4096] = [0; 4096];
    let mut dir: [::core::ffi::c_char; 4096] = [0; 4096];
    let mut name: [::core::ffi::c_char; 300] = [0; 300];
    snprintf(
        &raw mut tmp as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/.p%d.tmp\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.out as *mut ::core::ffi::c_char,
        seq,
    );
    snprintf(
        &raw mut dir as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/p%d\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.out as *mut ::core::ffi::c_char,
        seq,
    );
    let mut ok: bool = mkdir(&raw mut tmp as *mut ::core::ffi::c_char, 0o700 as __mode_t)
        == 0 as ::core::ffi::c_int;
    snprintf(
        &raw mut name as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 300]>() as size_t,
        b"%s.pdf\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.job as *mut ::core::ffi::c_char,
    );
    if ok {
        let tmp_dir = std::ffi::CStr::from_ptr(tmp.as_ptr()).to_string_lossy();
        let pdf_name = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy();
        match crate::publish_dedup::place_artifact(
            std::path::Path::new(tmp_dir.as_ref()),
            pdf_name.as_ref(),
            pdf_bytes,
            pdf_reuse.as_deref(),
        ) {
            Ok(n) => bytes_written = bytes_written.wrapping_add(n),
            Err(_) => ok = false,
        }
    }
    if ok as ::core::ffi::c_int != 0 && with_synctex as ::core::ffi::c_int != 0 {
        let mut p: [::core::ffi::c_char; 4096] = [0; 4096];
        snprintf(
            &raw mut p as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
            b"%s/%s.synctex\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut tmp as *mut ::core::ffi::c_char,
            &raw mut cfg.job as *mut ::core::ffi::c_char,
        );
        let linked = sync_reuse.as_ref().is_some_and(|source| {
            crate::publish_dedup::link_or_false(source, std::path::Path::new(
                std::ffi::CStr::from_ptr(p.as_ptr()).to_string_lossy().as_ref(),
            ))
        });
        if !linked {
            let mut f: *mut FILE = fopen(
                &raw mut p as *mut ::core::ffi::c_char,
                b"wb\0" as *const u8 as *const ::core::ffi::c_char,
            ) as *mut FILE;
            ok = !f.is_null();
            if !f.is_null() {
                write_synctex(f, (*cur).synctex, ncur);
                ok = fclose(f) == 0 as ::core::ffi::c_int;
                if ok {
                    if let Ok(meta) = std::fs::metadata(std::ffi::CStr::from_ptr(p.as_ptr()).to_string_lossy().as_ref()) {
                        bytes_written = bytes_written.wrapping_add(meta.len());
                    }
                }
            }
        }
    }
    snprintf(
        &raw mut name as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 300]>() as size_t,
        b"%s.log\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.job as *mut ::core::ffi::c_char,
    );
    if ok {
        let tmp_dir = std::ffi::CStr::from_ptr(tmp.as_ptr()).to_string_lossy();
        let log_name = std::ffi::CStr::from_ptr(name.as_ptr()).to_string_lossy();
        match crate::publish_dedup::place_artifact(
            std::path::Path::new(tmp_dir.as_ref()),
            log_name.as_ref(),
            log_bytes,
            log_reuse.as_deref(),
        ) {
            Ok(n) => bytes_written = bytes_written.wrapping_add(n),
            Err(_) => ok = false,
        }
    }
    ok = ok as ::core::ffi::c_int != 0
        && rename(
            &raw mut tmp as *mut ::core::ffi::c_char,
            &raw mut dir as *mut ::core::ffi::c_char,
        ) == 0 as ::core::ffi::c_int;
    pbuf_free(&raw mut pdf);
    if !ok {
        remove_dir(&raw mut tmp as *mut ::core::ffi::c_char);
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"io\0" as *const u8 as *const ::core::ffi::c_char,
            strerror(*__errno_location()),
        );
        pbuf_free(&raw mut warnings);
        return true_0 != 0;
    }
    artifacts[slot as usize].used = true_0 != 0;
    artifacts[slot as usize].seq = seq;
    {
        let dir_s = std::ffi::CStr::from_ptr(dir.as_ptr()).to_string_lossy();
        let job = std::ffi::CStr::from_ptr(cfg.job.as_ptr()).to_string_lossy();
        let base = format!("{dir_s}/{job}");
        *crate::publish_dedup::kept()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(crate::publish_dedup::Kept {
            seq,
            complete,
            stamp,
            pdf: std::path::PathBuf::from(format!("{base}.pdf")),
            log: std::path::PathBuf::from(format!("{base}.log")),
            sync: std::path::PathBuf::from(format!("{base}.synctex")),
        });
        if bytes_written > 0 {
            eprintln!("[publish] bytes_written={bytes_written} seq={seq}");
        }
        force_publish = false;
    }
    let mut first: [::core::ffi::c_char; 512] = [0; 512];
    let mut errors: ::core::ffi::c_int = log_errors(
        (*cur).log,
        &raw mut first as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 512]>() as size_t,
    );
    let mut ev: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    pbuf_printf(
        &raw mut ev,
        b"{\"event\":\"published\",\"seq\":%d,\"generation\":%lld,\"complete\":%s,\"pages\":%d,\"current_pages\":%d,\"errors\":%d,\"elapsed_ms\":%lld,\"pdf_ms\":%lld,\"dir\":\0"
            as *const u8 as *const ::core::ffi::c_char,
        seq,
        gen,
        if complete as ::core::ffi::c_int != 0 {
            b"true\0" as *const u8 as *const ::core::ffi::c_char
        } else {
            b"false\0" as *const u8 as *const ::core::ffi::c_char
        },
        total,
        ncur,
        errors,
        now_ms() - generation_start_ms,
        now_ms() - t0,
    );
    json_write_string(
        &raw mut ev,
        &raw mut dir as *mut ::core::ffi::c_char,
        strlen(&raw mut dir as *mut ::core::ffi::c_char),
    );
    let mut p_0: [::core::ffi::c_char; 4096] = [0; 4096];
    snprintf(
        &raw mut p_0 as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/%s.pdf\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut dir as *mut ::core::ffi::c_char,
        &raw mut cfg.job as *mut ::core::ffi::c_char,
    );
    pbuf_puts(&raw mut ev, b",\"pdf\":\0" as *const u8 as *const ::core::ffi::c_char);
    json_write_string(
        &raw mut ev,
        &raw mut p_0 as *mut ::core::ffi::c_char,
        strlen(&raw mut p_0 as *mut ::core::ffi::c_char),
    );
    pbuf_printf(
        &raw mut ev,
        b",\"coherent\":%s\0" as *const u8 as *const ::core::ffi::c_char,
        if total == ncur {
            b"true\0" as *const u8 as *const ::core::ffi::c_char
        } else {
            b"false\0" as *const u8 as *const ::core::ffi::c_char
        },
    );
    if with_synctex {
        snprintf(
            &raw mut p_0 as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
            b"%s/%s.synctex\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut dir as *mut ::core::ffi::c_char,
            &raw mut cfg.job as *mut ::core::ffi::c_char,
        );
        pbuf_puts(
            &raw mut ev,
            b",\"synctex\":\0" as *const u8 as *const ::core::ffi::c_char,
        );
        json_write_string(
            &raw mut ev,
            &raw mut p_0 as *mut ::core::ffi::c_char,
            strlen(&raw mut p_0 as *mut ::core::ffi::c_char),
        );
    }
    snprintf(
        &raw mut p_0 as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/%s.log\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut dir as *mut ::core::ffi::c_char,
        &raw mut cfg.job as *mut ::core::ffi::c_char,
    );
    pbuf_puts(&raw mut ev, b",\"log\":\0" as *const u8 as *const ::core::ffi::c_char);
    json_write_string(
        &raw mut ev,
        &raw mut p_0 as *mut ::core::ffi::c_char,
        strlen(&raw mut p_0 as *mut ::core::ffi::c_char),
    );
    if errors != 0 {
        pbuf_puts(
            &raw mut ev,
            b",\"first_error\":\0" as *const u8 as *const ::core::ffi::c_char,
        );
        json_write_string(
            &raw mut ev,
            &raw mut first as *mut ::core::ffi::c_char,
            strlen(&raw mut first as *mut ::core::ffi::c_char),
        );
    }
    // Warnings belong to the published snapshot, including deferred older
    // generations; do not attach the current global service state to it.
    if !(*cur).log.is_null() {
        let text = String::from_utf8_lossy(std::slice::from_raw_parts((*(*cur).log).data, (*(*cur).log).len));
        for line in text.lines().filter(|line|line.starts_with("Pitex embedded auxiliary warning: ")) {
            if let Ok(warning) = std::ffi::CString::new(line.replace('\0', "\u{fffd}")) {
                pbuf_printf(&raw mut warnings, b"%s\n\0".as_ptr().cast(), warning.as_ptr());
            }
        }
    }
    if warnings.len != 0 {
        pbuf_puts(
            &raw mut ev,
            b",\"warnings\":\0" as *const u8 as *const ::core::ffi::c_char,
        );
        let text=crate::preview_diagnostics::excerpt(std::slice::from_raw_parts(warnings.data,warnings.len));
        json_write_string(&raw mut ev,text.as_ptr().cast(),text.len());
    }
    pbuf_printf(
        &raw mut ev,
        b",\"bytes_written\":%llu\0" as *const u8 as *const ::core::ffi::c_char,
        bytes_written,
    );
    pbuf_putc(&raw mut ev, '}' as i32);
    emit(&raw mut ev);
    pbuf_free(&raw mut ev);
    pbuf_free(&raw mut warnings);
    last_publish_ms = now_ms();
    last_publish_cost_ms = last_publish_ms - t0;
    current_seq = if complete as ::core::ffi::c_int != 0 {
        seq
    } else {
        0 as ::core::ffi::c_int
    };
    cap_log_file();
    return true_0 != 0;
}
unsafe extern "C" fn release(mut seq: ::core::ffi::c_int) {
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < MAX_UNRELEASED {
        if artifacts[i as usize].used as ::core::ffi::c_int != 0
            && artifacts[i as usize].seq == seq
        {
            let mut dir: [::core::ffi::c_char; 4096] = [0; 4096];
            let written = snprintf(
                &raw mut dir as *mut ::core::ffi::c_char,
                ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
                b"%s/p%d\0" as *const u8 as *const ::core::ffi::c_char,
                &raw mut cfg.out as *mut ::core::ffi::c_char,
                seq,
            );
            if pitex_preview_engine::c_printf_fits(
                written,
                ::core::mem::size_of::<[::core::ffi::c_char; 4096]>(),
            ) {
                remove_dir(&raw mut dir as *mut ::core::ffi::c_char);
            } else {
                fprintf(
                    stderr,
                    b"[error] artifact path does not fit\n\0" as *const u8
                        as *const ::core::ffi::c_char,
                );
            }
            artifacts[i as usize].used = false_0 != 0;
        }
        i += 1;
    }
    if pending_valid as ::core::ffi::c_int != 0
        && publish(&raw mut pending, pending_complete, pending_generation)
            as ::core::ffi::c_int != 0
    {
        pending_valid = false_0 != 0;
        snapshot_clear(&raw mut pending);
    }
}
unsafe extern "C" fn emit_failed(
    mut log: *const tbuf,
    mut code: *const ::core::ffi::c_char,
    mut fallback: *const ::core::ffi::c_char,
) {
    let mut first: [::core::ffi::c_char; 512] = [0; 512];
    let mut errors: ::core::ffi::c_int = log_errors(
        log,
        &raw mut first as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 512]>() as size_t,
    );
    current_seq = 0 as ::core::ffi::c_int;
    let mut b: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    pbuf_printf(
        &raw mut b,
        b"{\"event\":\"failed\",\"generation\":%lld,\"code\":\"%s\",\"errors\":%d,\"message\":\0"
            as *const u8 as *const ::core::ffi::c_char,
        generation,
        code,
        errors,
    );
    let mut m: *const ::core::ffi::c_char = if errors != 0 {
        &raw mut first as *mut ::core::ffi::c_char as *const ::core::ffi::c_char
    } else {
        fallback
    };
    json_write_string(&raw mut b, m, strlen(m));
    if !log.is_null() && (*log).len != 0 {
        let mut n: size_t = if (*log).len > 8192 as size_t {
            8192 as size_t
        } else {
            (*log).len
        };
        pbuf_puts(
            &raw mut b,
            b",\"log_tail\":\0" as *const u8 as *const ::core::ffi::c_char,
        );
        json_write_string(
            &raw mut b,
            ((*log).data as *const ::core::ffi::c_char)
                .offset((*log).len as isize)
                .offset(-(n as isize)),
            n,
        );
    }
    pbuf_putc(&raw mut b, '}' as i32);
    emit(&raw mut b);
    pbuf_free(&raw mut b);
}
unsafe extern "C" fn find_diff(
    mut buf: *const tbuf,
    mut data: *const ::core::ffi::c_void,
    mut size: size_t,
) -> ::core::ffi::c_int {
    let mut ptr: *const ::core::ffi::c_uchar = data as *const ::core::ffi::c_uchar;
    let mut len: size_t = if (*buf).len < size { (*buf).len } else { size };
    let mut i: size_t = 0;
    i = 0 as size_t;
    while i < len
        && *(*buf).data.offset(i as isize) as ::core::ffi::c_int
            == *ptr.offset(i as isize) as ::core::ffi::c_int
    {
        i = i.wrapping_add(1);
    }
    return i as ::core::ffi::c_int;
}
unsafe extern "C" fn vfs_key(
    mut abs: *const ::core::ffi::c_char,
    mut out: *mut ::core::ffi::c_char,
) -> bool {
    let root = std::ffi::CStr::from_ptr(&raw const cfg.root as *const ::core::ffi::c_char)
        .to_string_lossy();
    let main_dir =
        std::ffi::CStr::from_ptr(&raw const cfg.main_dir as *const ::core::ffi::c_char)
            .to_string_lossy();
    let abs_str = std::ffi::CStr::from_ptr(abs).to_string_lossy();
    let key = crate::embedded_aux::vfs_key_for_path(
        root.as_ref(),
        main_dir.as_ref(),
        abs_str.as_ref(),
    );
    let Ok(key_c) = std::ffi::CString::new(key) else {
        return false_0 != 0;
    };
    snprintf(
        out as *mut ::core::ffi::c_char,
        PATH_MAX as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        key_c.as_ptr(),
    );
    return true_0 != 0;
}
unsafe extern "C" fn canonical_path(
    mut abs: *const ::core::ffi::c_char,
    mut out: *mut ::core::ffi::c_char,
) {
    if !realpath(abs, out as *mut ::core::ffi::c_char).is_null() {
        return;
    }
    snprintf(
        out as *mut ::core::ffi::c_char,
        PATH_MAX as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        abs,
    );
    let mut slash: *mut ::core::ffi::c_char = strrchr(
        out as *const ::core::ffi::c_char,
        '/' as i32,
    );
    if slash.is_null() {
        return;
    }
    let mut leaf: [::core::ffi::c_char; 4096] = [0; 4096];
    snprintf(
        &raw mut leaf as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        slash.offset(1 as ::core::ffi::c_int as isize),
    );
    *slash = 0 as ::core::ffi::c_char;
    let mut parent: [::core::ffi::c_char; 4096] = [0; 4096];
    if realpath(
            if *out.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int != 0 {
                out as *const ::core::ffi::c_char
            } else {
                b"/\0" as *const u8 as *const ::core::ffi::c_char
            },
            &raw mut parent as *mut ::core::ffi::c_char,
        )
        .is_null()
    {
        *slash = '/' as i32 as ::core::ffi::c_char;
        return;
    }
    snprintf(
        out as *mut ::core::ffi::c_char,
        PATH_MAX as size_t,
        b"%s/%s\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut parent as *mut ::core::ffi::c_char,
        &raw mut leaf as *mut ::core::ffi::c_char,
    );
}
// The original editor buffers remain separate from generated preview overlays.
// Services never write a bibliography, cache, or modified source into the project.
static mut AUX_ORIGINAL_BUFFERS: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
static mut AUX_GENERATED_FILES: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
static mut AUX_GENERATED_INDICES: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
static mut AUX_INDEX_STYLE_SNAPSHOTS: std::collections::BTreeMap<String, Option<String>> = std::collections::BTreeMap::new();
static mut REQUESTED_PREVIEW_PROGRAM: Option<String> = None;
static mut AUX_WARNINGS: Vec<String> = Vec::new();
static mut AUX_SOURCE_WARNINGS: Vec<String> = Vec::new();
// Of the last finished pass; the snapshots of the next one still carry it.
static mut AUX_UNSERVED_WARNINGS: Vec<String> = Vec::new();
/// The editor's text for the file `path` names, in any spelling.
unsafe fn aux_editor_buffer(path: &str) -> Option<String> {
    AUX_ORIGINAL_BUFFERS.get(&crate::embedded_aux::canonical_vfs_key_for_engine(path)).cloned()
}
unsafe fn aux_load_original(path: &str) -> Option<String> {
    if crate::embedded_aux::searched_in_tex_tree(path) {
        if let Ok(name) = std::ffi::CString::new(path) {
            if let Some(found) = crate::xetex_common_texlive_provider::texlive_user_file_before_cwd(&name, None) {
                let found = found.to_string_lossy();
                if let Some(text) = aux_editor_buffer(&found) { return Some(text); }
                if let Some(text) = crate::embedded_aux::read_regular_file_bounded(
                    std::path::Path::new(found.as_ref()),
                    libc::O_NONBLOCK,
                    crate::embedded_aux::MAX_AUX_READ_BYTES,
                ) {
                    return Some(text);
                }
            }
        }
    }
    // BibTeX does not read a bare database name beside the paper when
    // BIBINPUTS leaves that folder out.
    if !path.ends_with(".bib") || crate::xetex_common_texlive_provider::texlive_searches_cwd(path) {
        if let Some(text) = AUX_ORIGINAL_BUFFERS.get(path) { return Some(text.clone()); }
        if let Some(text) = aux_editor_buffer(path) { return Some(text); }
        let main_dir = std::ffi::CStr::from_ptr(cfg.main_dir.as_ptr()).to_string_lossy();
        if let Some(text) = crate::embedded_aux::read_regular_file_bounded(
            &std::path::Path::new(main_dir.as_ref()).join(path),
            libc::O_NONBLOCK,
            crate::embedded_aux::MAX_AUX_READ_BYTES,
        ) {
            return Some(text);
        }
        if let Some(found) = std::ffi::CString::new(path)
            .ok()
            .and_then(|name| crate::xetex_common_texlive_provider::texlive_other_case(&name))
        {
            let found = found.to_string_lossy();
            if let Some(text) = aux_editor_buffer(&found) { return Some(text); }
            if let Some(text) = crate::embedded_aux::read_regular_file_bounded(
                std::path::Path::new(found.as_ref()),
                libc::O_NONBLOCK,
                crate::embedded_aux::MAX_AUX_READ_BYTES,
            ) {
                return Some(text);
            }
        }
    }
    // Read package metadata through the same in-process TeX Live provider used
    // by the engine, so BBL version tags match the installed biblatex version.
    if crate::embedded_aux::searched_in_tex_tree(path) {
        if let Ok(name) = std::ffi::CString::new(path) {
            if let Some(found) = crate::xetex_common_texlive_provider::texlive_search(&name) {
                let found = found.to_string_lossy();
                if let Some(text) = aux_editor_buffer(&found) { return Some(text); }
                return crate::embedded_aux::read_regular_file_bounded(
                    std::path::Path::new(found.as_ref()),
                    libc::O_NONBLOCK,
                    crate::embedded_aux::MAX_AUX_READ_BYTES,
                );
            }
        }
    }
    None
}
unsafe fn prepare_embedded_auxiliary_files() {
    let main = std::ffi::CStr::from_ptr(cfg.tex_name.as_ptr()).to_string_lossy().into_owned();
    let prepared = crate::embedded_aux::prepare(&main, |path| aux_load_original(path));
    let new_files = prepared.files.keys().cloned().collect::<std::collections::BTreeSet<_>>();
    for old in AUX_GENERATED_FILES.difference(&new_files).cloned().collect::<Vec<_>>() {
        if let Ok(key) = std::ffi::CString::new(old.as_str()) {
            if let Some(original) = aux_load_original(&old).map(|text| crate::embedded_aux::file_bytes(&text)) {
                interpret_open(key.as_ptr(), original.as_ptr().cast(), original.len());
            } else {
                interpret_close(key.as_ptr());
            }
        }
    }
    for (path,text) in prepared.files {
        let text = crate::embedded_aux::file_bytes(&text);
        if let Ok(key) = std::ffi::CString::new(path) { interpret_open(key.as_ptr(), text.as_ptr().cast(), text.len()); }
    }
    AUX_GENERATED_FILES = new_files;
    for ind_path in AUX_GENERATED_INDICES.iter().cloned().collect::<Vec<_>>() {
        if aux_load_original(&ind_path).is_some() {
            AUX_GENERATED_INDICES.remove(&ind_path);
            if let Ok(key) = std::ffi::CString::new(ind_path.as_str()) {
                interpret_close(key.as_ptr());
            }
        }
    }
    AUX_SOURCE_WARNINGS = prepared.warnings[prepared.bibliography_warning_count..].to_vec();
    AUX_WARNINGS = prepared.warnings;
    for warning in &AUX_WARNINGS { eprintln!("[embedded auxiliary] {warning}"); }
}

unsafe fn aux_load_after_pass(path: &str) -> Option<String> {
    if path.ends_with(".aux") || path.ends_with(".bcf") {
        if let Ok(key)=std::ffi::CString::new(path) {
            let entry=filesystem_lookup(txp_engine_fs(engine),key.as_ptr());
            if !entry.is_null() && (*entry).seen>=0 && (*entry).saved.level==FILE_WRITE && !(*entry).saved.data.is_null() {
                let data=(*entry).saved.data;
                return Some(crate::embedded_aux::bib_text(std::slice::from_raw_parts((*data).data,(*data).len)));
            }
            if !entry.is_null() && (*entry).edit_data_from_convergence && !(*entry).edit_data.is_null() {
                let data=(*entry).edit_data;
                return Some(crate::embedded_aux::bib_text(std::slice::from_raw_parts((*data).data,(*data).len)));
            }
        }
        // Only actual outputs from this embedded session are authoritative;
        // an unrelated previous on-disk AUX/BCF must not drive new citations.
        return None;
    }
    if path.ends_with(".bib") || path.ends_with(".bst") {
        if let Ok(key)=std::ffi::CString::new(path) {
            let entry=filesystem_lookup(txp_engine_fs(engine),key.as_ptr());
            if !entry.is_null() && (*entry).seen>=0 && (*entry).saved.level==FILE_WRITE && !(*entry).saved.data.is_null() {
                let data=(*entry).saved.data;
                return Some(crate::embedded_aux::bib_text(std::slice::from_raw_parts((*data).data,(*data).len)));
            }
            if !entry.is_null() && (*entry).edit_data_from_convergence && !(*entry).edit_data.is_null() {
                let data=(*entry).edit_data;
                return Some(crate::embedded_aux::bib_text(std::slice::from_raw_parts((*data).data,(*data).len)));
            }
        }
    }
    aux_load_original(path)
}
/// Bibliographies beside the main one that this pass wrote an AUX for and whose
/// BBL TeX asked for in vain (multibib, chapterbib, bibunits, bibtopic). A chapter's
/// \bibdata without such a request belongs to the main bibliography.
unsafe fn unserved_bibliographies() -> Option<String> {
    let main = std::ffi::CStr::from_ptr(cfg.tex_name.as_ptr()).to_string_lossy();
    let main = std::path::Path::new(main.as_ref()).file_stem().unwrap_or_default();
    let fs = txp_engine_fs(engine);
    let mut jobs = Vec::new();
    let mut index = 0;
    loop {
        let entry = filesystem_scan(fs, &raw mut index);
        if entry.is_null() { break; }
        let path = std::ffi::CStr::from_ptr((*entry).path).to_string_lossy();
        let Some(job) = path.strip_suffix(".aux").filter(|job| std::ffi::OsStr::new(job) != main) else { continue; };
        if (*entry).seen < 0 || (*entry).saved.level != FILE_WRITE || (*entry).saved.data.is_null() { continue; }
        let data = (*entry).saved.data;
        if !crate::preview_diagnostics::names_bibliography(std::slice::from_raw_parts((*data).data, (*data).len)) { continue; }
        let Ok(bbl) = std::ffi::CString::new(format!("{job}.bbl")) else { continue; };
        let bbl = filesystem_lookup(fs, bbl.as_ptr());
        if bbl.is_null() || (*bbl).seen < 0 { continue; }
        // A BBL of the project serves, a stub that TeX wrote (bibtopic) does not.
        let written = if !(*bbl).saved.data.is_null() { (*bbl).saved.data }
            else if !(*bbl).edit_data.is_null() { if (*bbl).edit_data_from_convergence { (*bbl).edit_data } else { continue } }
            else if !(*bbl).fs_data.is_null() { continue }
            else { ::core::ptr::null_mut() };
        if written.is_null() || !crate::preview_diagnostics::holds_references(std::slice::from_raw_parts((*written).data, (*written).len)) {
            jobs.push(job.to_string());
        }
    }
    crate::preview_diagnostics::unserved_bibliographies(jobs)
}
unsafe fn load_index_style(style_name: &str) -> Option<String> {
    if !crate::preview_diagnostics::is_safe_style_name(style_name) {
        return None;
    }
    aux_load_original(style_name).or_else(|| {
        if !style_name.ends_with(".ist") {
            aux_load_original(&format!("{style_name}.ist"))
        } else {
            None
        }
    })
}
unsafe fn index_styles_changed() -> bool {
    AUX_INDEX_STYLE_SNAPSHOTS
        .iter()
        .any(|(style_name, recorded)| load_index_style(style_name) != *recorded)
}
fn is_known_non_index_ext(ext: &str) -> bool {
    matches!(
        ext,
        "aux"
            | "log"
            | "toc"
            | "lof"
            | "lot"
            | "out"
            | "nav"
            | "snm"
            | "vrb"
            | "bcf"
            | "bbl"
            | "blg"
            | "glo"
            | "acn"
            | "nlo"
            | "gls"
            | "acr"
            | "nls"
            | "fls"
            | "pdf"
            | "xdv"
            | "dvi"
            | "tex"
            | "sty"
            | "cls"
            | "idx"
            | "ind"
            | "ilg"
            | "synctex"
            | "glstex"
            | "ist"
            | "bib"
            | "bst"
    )
}
/// Indices that this pass wrote an IDX (or CTAN `index` secondary raw index)
/// for and whose output file TeX asked for, built in-process when no
/// author-provided or TeX-written output exists. Returns
/// `(generated_ind_files, unserved_index_jobs)`.
unsafe fn collect_embedded_indices() -> (std::collections::BTreeMap<String, String>, Vec<String>) {
    let fs = txp_engine_fs(engine);
    let log = txp_engine_log(engine);
    let log_bytes = if !log.is_null() && !(*log).data.is_null() {
        std::slice::from_raw_parts((*log).data, (*log).len)
    } else {
        &[]
    };
    let main_job = std::ffi::CStr::from_ptr(cfg.job.as_ptr()).to_string_lossy();
    let requests = crate::preview_diagnostics::index_requests_from_log(log_bytes, &main_job);
    let mut custom_pairs: Vec<(String, String)> = Vec::new();
    let mut seen_non_written: Vec<String> = Vec::new();
    let mut scan_index = 0;
    loop {
        let entry = filesystem_scan(fs, &raw mut scan_index);
        if entry.is_null() { break; }
        if (*entry).seen < 0 { continue; }
        let path = std::ffi::CStr::from_ptr((*entry).path).to_string_lossy();
        if (*entry).saved.level != FILE_WRITE {
            seen_non_written.push(path.as_ref().to_string());
        }
        if path.ends_with(".tex") || path.ends_with(".sty") || path.ends_with(".cls") {
            let text = if !(*entry).edit_data.is_null() {
                let data = (*entry).edit_data;
                (!(*data).data.is_null()).then(|| {
                    String::from_utf8_lossy(std::slice::from_raw_parts((*data).data, (*data).len))
                        .into_owned()
                })
            } else if !(*entry).fs_data.is_null() {
                let data = (*entry).fs_data;
                (!(*data).data.is_null()).then(|| {
                    String::from_utf8_lossy(std::slice::from_raw_parts((*data).data, (*data).len))
                        .into_owned()
                })
            } else if (*entry).saved.level == FILE_WRITE && !(*entry).saved.data.is_null() {
                let data = (*entry).saved.data;
                (!(*data).data.is_null()).then(|| {
                    String::from_utf8_lossy(std::slice::from_raw_parts((*data).data, (*data).len))
                        .into_owned()
                })
            } else {
                aux_load_original(&path)
            };
            if let Some(text) = text {
                for (raw_ext, out_ext) in
                    crate::preview_diagnostics::custom_index_pairs_from_tex(&text)
                {
                    let raw_ext = raw_ext.trim_start_matches('.');
                    let out_ext = out_ext.trim_start_matches('.');
                    if !raw_ext.is_empty() && !out_ext.is_empty() {
                        let pair = (raw_ext.to_string(), out_ext.to_string());
                        if !custom_pairs.contains(&pair) {
                            custom_pairs.push(pair);
                        }
                    }
                }
            }
        }
    }
    let mut generated = std::collections::BTreeMap::new();
    let mut unserved = Vec::new();
    let mut style_snapshots = std::collections::BTreeMap::new();
    let mut index = 0;
    loop {
        let entry = filesystem_scan(fs, &raw mut index);
        if entry.is_null() { break; }
        if (*entry).seen < 0 || (*entry).saved.level != FILE_WRITE || (*entry).saved.data.is_null() { continue; }
        let data = (*entry).saved.data;
        if (*data).data.is_null() { continue; }
        let bytes = std::slice::from_raw_parts((*data).data, (*data).len);
        if bytes.iter().all(|b| b.is_ascii_whitespace()) { continue; }
        let path = std::ffi::CStr::from_ptr((*entry).path).to_string_lossy();
        if let Some(job) = path.strip_suffix(".idx") {
            let tags = crate::preview_diagnostics::splitidx_tags(bytes);
            if !tags.is_empty() {
                for tag in tags {
                    let sub_job = format!("{job}-{tag}");
                    let sub_ind = format!("{sub_job}.ind");
                    let Ok(sub_key) = std::ffi::CString::new(sub_ind.as_str()) else { continue; };
                    let sub_entry = filesystem_lookup(fs, sub_key.as_ptr());
                    if sub_entry.is_null() || (*sub_entry).seen < 0 { continue; }
                    if aux_load_original(&sub_ind).is_some() { continue; }
                    if ((*sub_entry).saved.level == FILE_WRITE && !(*sub_entry).saved.data.is_null())
                        || !(*sub_entry).edit_data.is_null()
                        || !(*sub_entry).fs_data.is_null()
                    {
                        continue;
                    }
                    unserved.push(sub_job);
                }
            }
            let ind_path = format!("{job}.ind");
            let Ok(ind_key) = std::ffi::CString::new(ind_path.as_str()) else { continue; };
            let ind_entry = filesystem_lookup(fs, ind_key.as_ptr());
            if ind_entry.is_null() || (*ind_entry).seen < 0 { continue; }
            // Author-provided `.ind` in the project or editor buffers always wins.
            if aux_load_original(&ind_path).is_some() { continue; }
            // A `.ind` that TeX itself wrote in this pass also wins.
            if (*ind_entry).saved.level == FILE_WRITE && !(*ind_entry).saved.data.is_null() { continue; }
            let ind_text = match requests.get(job) {
                Some(req) if req.unsupported_reason.is_some() => {
                    unserved.push(job.to_string());
                    continue;
                }
                Some(req) => {
                    let opts = crate::preview_diagnostics::IndexBuildOptions {
                        disable_implicit_ranges: req.disable_implicit_ranges,
                        compress_blanks: req.compress_blanks,
                    };
                    if let Some(style_name) = req.style.as_deref() {
                        let style_text = load_index_style(style_name);
                        style_snapshots.insert(style_name.to_string(), style_text.clone());
                        let Some(text) = style_text else {
                            unserved.push(job.to_string());
                            continue;
                        };
                        let Ok(style) = crate::preview_diagnostics::parse_index_style(&text) else {
                            unserved.push(job.to_string());
                            continue;
                        };
                        crate::preview_diagnostics::build_index_with_options(bytes, &style, opts)
                    } else {
                        let style = crate::preview_diagnostics::IndexStyle::default();
                        crate::preview_diagnostics::build_index_with_options(bytes, &style, opts)
                    }
                }
                None => crate::preview_diagnostics::build_index(bytes),
            };
            if let Some(ind_text) = ind_text {
                generated.insert(ind_path, ind_text);
            } else if ((*ind_entry).edit_data.is_null() && (*ind_entry).fs_data.is_null())
                || AUX_GENERATED_INDICES.contains(&ind_path)
            {
                unserved.push(job.to_string());
            }
            continue;
        }
        let Some((job, raw_ext)) = path.rsplit_once('.') else { continue; };
        if job.is_empty()
            || raw_ext.is_empty()
            || raw_ext.contains('/')
            || raw_ext.contains('\\')
            || is_known_non_index_ext(raw_ext)
        {
            continue;
        }
        if !crate::preview_diagnostics::has_makeindex_entries(bytes) {
            continue;
        }
        let mut has_declared = false;
        let mut out_path = None;
        for (r, o) in &custom_pairs {
            if r == raw_ext {
                has_declared = true;
                let cand = format!("{job}.{o}");
                if let Ok(key) = std::ffi::CString::new(cand.as_str()) {
                    let cand_entry = filesystem_lookup(fs, key.as_ptr());
                    if !cand_entry.is_null() && (*cand_entry).seen >= 0 {
                        out_path = Some(cand);
                        break;
                    }
                }
            }
        }
        if out_path.is_none() && !has_declared {
            if let Some(prefix) = raw_ext.strip_suffix("dx") {
                let cand = format!("{job}.{prefix}nd");
                if let Ok(key) = std::ffi::CString::new(cand.as_str()) {
                    let cand_entry = filesystem_lookup(fs, key.as_ptr());
                    if !cand_entry.is_null() && (*cand_entry).seen >= 0 {
                        out_path = Some(cand);
                    }
                }
            } else {
                let mut matches = seen_non_written.iter().filter(|cand| {
                    cand.rsplit_once('.').is_some_and(|(cand_job, ext)| {
                        cand_job == job
                            && !ext.is_empty()
                            && !ext.contains('/')
                            && !ext.contains('\\')
                            && ext != raw_ext
                            && !is_known_non_index_ext(ext)
                    })
                });
                if let (Some(first), None) = (matches.next(), matches.next()) {
                    out_path = Some(first.clone());
                }
            }
        }
        let Some(out_path) = out_path else { continue; };
        let Ok(out_key) = std::ffi::CString::new(out_path.as_str()) else { continue; };
        let out_entry = filesystem_lookup(fs, out_key.as_ptr());
        if out_entry.is_null() || (*out_entry).seen < 0 { continue; }
        // Author-provided index output in the project or editor buffers always wins.
        if aux_load_original(&out_path).is_some() { continue; }
        // An index output that TeX itself wrote in this pass also wins.
        if (*out_entry).saved.level == FILE_WRITE && !(*out_entry).saved.data.is_null() { continue; }
        let req = requests
            .get(path.as_ref())
            .or_else(|| path.strip_prefix("./").and_then(|p| requests.get(p)));
        let ind_text = match req {
            Some(req) if req.unsupported_reason.is_some() => continue,
            Some(req) => {
                let opts = crate::preview_diagnostics::IndexBuildOptions {
                    disable_implicit_ranges: req.disable_implicit_ranges,
                    compress_blanks: req.compress_blanks,
                };
                if let Some(style_name) = req.style.as_deref() {
                    let style_text = load_index_style(style_name);
                    style_snapshots.insert(style_name.to_string(), style_text.clone());
                    let Some(text) = style_text else { continue; };
                    let Ok(style) = crate::preview_diagnostics::parse_index_style(&text) else {
                        continue;
                    };
                    crate::preview_diagnostics::build_index_with_options(bytes, &style, opts)
                } else {
                    let style = crate::preview_diagnostics::IndexStyle::default();
                    crate::preview_diagnostics::build_index_with_options(bytes, &style, opts)
                }
            }
            None => crate::preview_diagnostics::build_index(bytes),
        };
        if let Some(ind_text) = ind_text {
            generated.insert(out_path, ind_text);
        }
    }
    AUX_INDEX_STYLE_SNAPSHOTS = style_snapshots;
    (generated, unserved)
}
/// Glossaries, acronyms, and nomenclature lists that this pass wrote an input
/// file for (`.glo`, `.acn`, `.nlo`, or any dynamic `\@newglossary` pair in
/// `.aux`) or requested via `bib2gls` (`\glsxtr@resource` in `.aux`) and whose
/// output file TeX asked for in vain.
unsafe fn unserved_glossaries() -> Option<String> {
    let fs = txp_engine_fs(engine);
    let mut pairs: std::collections::BTreeSet<(String, String)> = [
        ("glo".to_string(), "gls".to_string()),
        ("acn".to_string(), "acr".to_string()),
        ("nlo".to_string(), "nls".to_string()),
    ]
    .into_iter()
    .collect();
    let mut glstex_candidates: Vec<(Option<String>, String)> = Vec::new();
    let mut aux_index = 0;
    loop {
        let entry = filesystem_scan(fs, &raw mut aux_index);
        if entry.is_null() { break; }
        if (*entry).seen < 0 || (*entry).saved.level != FILE_WRITE || (*entry).saved.data.is_null() {
            continue;
        }
        let path = std::ffi::CStr::from_ptr((*entry).path).to_string_lossy();
        if !path.ends_with(".aux") {
            continue;
        }
        let data = (*entry).saved.data;
        if (*data).data.is_null() {
            continue;
        }
        let bytes = std::slice::from_raw_parts((*data).data, (*data).len);
        for (in_ext, out_ext) in crate::preview_diagnostics::glossary_pairs_from_aux(bytes) {
            let in_ext = in_ext.trim_start_matches('.');
            let out_ext = out_ext.trim_start_matches('.');
            if !in_ext.is_empty() && !out_ext.is_empty() {
                pairs.insert((in_ext.to_string(), out_ext.to_string()));
            }
        }
        let aux_dir = path
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string);
        for resource in crate::preview_diagnostics::glsxtr_resources_from_aux(bytes) {
            let cand = (aux_dir.clone(), resource);
            if !glstex_candidates.contains(&cand) {
                glstex_candidates.push(cand);
            }
        }
    }
    let mut missing = Vec::new();
    let mut index = 0;
    loop {
        let entry = filesystem_scan(fs, &raw mut index);
        if entry.is_null() { break; }
        if (*entry).seen < 0 || (*entry).saved.level != FILE_WRITE || (*entry).saved.data.is_null() {
            continue;
        }
        let path = std::ffi::CStr::from_ptr((*entry).path).to_string_lossy();
        let matching_outputs: Vec<String> = pairs
            .iter()
            .filter_map(|(in_ext, out_ext)| {
                let suffix = format!(".{in_ext}");
                path.strip_suffix(&suffix).map(|job| format!("{job}.{out_ext}"))
            })
            .collect();
        if matching_outputs.is_empty() {
            continue;
        }
        let data = (*entry).saved.data;
        let bytes = std::slice::from_raw_parts((*data).data, (*data).len);
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        for out_path in matching_outputs {
            let Ok(out_key) = std::ffi::CString::new(out_path.as_str()) else { continue; };
            let out_entry = filesystem_lookup(fs, out_key.as_ptr());
            if out_entry.is_null() || (*out_entry).seen < 0 {
                continue;
            }
            if aux_load_original(&out_path).is_some() {
                continue;
            }
            if ((*out_entry).saved.level == FILE_WRITE && !(*out_entry).saved.data.is_null())
                || !(*out_entry).edit_data.is_null()
                || !(*out_entry).fs_data.is_null()
            {
                continue;
            }
            missing.push(out_path);
        }
    }
    for (aux_dir, resource) in glstex_candidates {
        let mut resolved = None;
        if let Some(dir) = aux_dir {
            let prefixed = format!("{dir}/{resource}");
            if let Ok(key) = std::ffi::CString::new(prefixed.as_str()) {
                let out_entry = filesystem_lookup(fs, key.as_ptr());
                if !out_entry.is_null() && (*out_entry).seen >= 0 {
                    resolved = Some((prefixed, out_entry));
                }
            }
        }
        if resolved.is_none() {
            if let Ok(key) = std::ffi::CString::new(resource.as_str()) {
                let out_entry = filesystem_lookup(fs, key.as_ptr());
                if !out_entry.is_null() && (*out_entry).seen >= 0 {
                    resolved = Some((resource, out_entry));
                }
            }
        }
        let Some((out_path, out_entry)) = resolved else {
            continue;
        };
        if aux_load_original(&out_path).is_some() {
            continue;
        }
        if ((*out_entry).saved.level == FILE_WRITE && !(*out_entry).saved.data.is_null())
            || !(*out_entry).edit_data.is_null()
            || !(*out_entry).fs_data.is_null()
        {
            continue;
        }
        missing.push(out_path);
    }
    crate::preview_diagnostics::unserved_glossaries(missing)
}
unsafe fn lualatex_fallback_warning() -> Option<String> {
    let main = std::ffi::CStr::from_ptr(cfg.tex_name.as_ptr())
        .to_string_lossy()
        .into_owned();
    let source = aux_load_original(&main).unwrap_or_default();
    if pitex_preview_engine::requests_lualatex(
        REQUESTED_PREVIEW_PROGRAM.as_deref(),
        source.as_bytes(),
    ) {
        Some(crate::preview_diagnostics::lualatex_fallback_warning())
    } else {
        None
    }
}
unsafe fn refresh_embedded_bibliography(
    generated_indices: &std::collections::BTreeMap<String, String>,
) -> bool {
    let main = std::ffi::CStr::from_ptr(cfg.tex_name.as_ptr())
        .to_string_lossy()
        .into_owned();
    let prepared = crate::embedded_aux::prepare_from_controls(&main, |path| aux_load_after_pass(path));
    AUX_WARNINGS = AUX_SOURCE_WARNINGS.clone();
    for warning in prepared.warnings {
        if !AUX_WARNINGS.contains(&warning) {
            AUX_WARNINGS.push(warning);
        }
    }
    let stale_indices: Vec<String> = AUX_GENERATED_INDICES
        .iter()
        .filter(|path| !generated_indices.contains_key(path.as_str()))
        .cloned()
        .collect();
    if prepared.files.is_empty() && generated_indices.is_empty() && stale_indices.is_empty() {
        return false;
    }
    let fs = txp_engine_fs(engine);
    let changed_files = prepared
        .files
        .iter()
        .chain(generated_indices.iter())
        .any(|(path, text)| {
            let Ok(key) = std::ffi::CString::new(path.as_str()) else { return false; };
            let entry = filesystem_lookup(fs, key.as_ptr());
            if entry.is_null() { return true; }
            let data = if !(*entry).edit_data.is_null() {
                (*entry).edit_data
            } else {
                (*entry).fs_data
            };
            data.is_null()
                || std::slice::from_raw_parts((*data).data, (*data).len)
                    != crate::embedded_aux::file_bytes(text)
        });
    let stale_needs_rerun = stale_indices.iter().any(|path| {
        let Ok(key) = std::ffi::CString::new(path.as_str()) else { return false; };
        let entry = filesystem_lookup(fs, key.as_ptr());
        !entry.is_null()
            && !(*entry).edit_data.is_null()
            && !(*entry).edit_data_from_convergence
            && (*entry).seen >= 0
    });
    if !changed_files && !stale_needs_rerun {
        for stale_ind in stale_indices {
            AUX_GENERATED_INDICES.remove(&stale_ind);
            if let Ok(key) = std::ffi::CString::new(stale_ind.as_str()) {
                interpret_close(key.as_ptr());
            }
        }
        return false;
    }
    // Carry the actual AUX/BCF and other TeX-generated files into the next
    // pass before replacing BBL/IND. The engine's existing convergence machinery
    // owns checkpoint state and keeps all output in its virtual filesystem.
    txp_engine_start_finishing(engine);
    let converging = txp_engine_finish_convergence(engine);
    txp_engine_begin_changes(engine);
    for (path, text) in prepared.files {
        let text = crate::embedded_aux::file_bytes(&text);
        if let Ok(key) = std::ffi::CString::new(path.as_str()) {
            interpret_open(key.as_ptr(), text.as_ptr().cast(), text.len());
            AUX_GENERATED_FILES.insert(path);
        }
    }
    for (path, text) in generated_indices {
        let text = crate::embedded_aux::file_bytes(text);
        if let Ok(key) = std::ffi::CString::new(path.as_str()) {
            interpret_open(key.as_ptr(), text.as_ptr().cast(), text.len());
            AUX_GENERATED_INDICES.insert(path.clone());
        }
    }
    for stale_ind in stale_indices {
        AUX_GENERATED_INDICES.remove(&stale_ind);
        if let Ok(key) = std::ffi::CString::new(stale_ind.as_str()) {
            interpret_close(key.as_ptr());
        }
    }
    let rolled_back = txp_engine_end_changes(engine);
    if !converging && !rolled_back {
        txp_engine_restart(engine);
    }
    txp_engine_step(engine, true);
    eprintln!("[embedded auxiliary] bibliography/index refreshed from executed TeX control files");
    true
}

unsafe extern "C" fn interpret_open(
    mut key: *const ::core::ffi::c_char,
    mut data: *const ::core::ffi::c_void,
    mut size: size_t,
) {
    let mut e: *mut fileentry_t = txp_engine_find_file(engine, key);
    let mut changed: ::core::ffi::c_int = -(1 as ::core::ffi::c_int);
    if !(*e).edit_data.is_null() && !(*e).edit_data_from_convergence {
        changed = find_diff((*e).edit_data, data, size);
        if changed == size as ::core::ffi::c_int && (*(*e).edit_data).len == size {
            return;
        }
        tbuf_drop((*e).edit_data);
        (*e).edit_data = tbuf_from_copy(data, size);
    } else {
        tbuf_drop((*e).edit_data);
        (*e).edit_data = tbuf_from_copy(data, size);
        (*e).edit_data_from_convergence = false_0 != 0;
        if !(*e).fs_data.is_null() {
            changed = find_diff((*e).fs_data, data, size);
            if changed == size as ::core::ffi::c_int && (*(*e).fs_data).len == size {
                changed = -(1 as ::core::ffi::c_int);
            }
        } else if (*e).seen >= 0 as ::core::ffi::c_int {
            changed = 0 as ::core::ffi::c_int;
        }
    }
    if changed >= 0 as ::core::ffi::c_int {
        txp_engine_notify_file_changes(engine, e, changed);
    }
}
unsafe extern "C" fn interpret_close(mut key: *const ::core::ffi::c_char) {
    let mut e: *mut fileentry_t = filesystem_lookup(txp_engine_fs(engine), key);
    if e.is_null() || (*e).edit_data.is_null()
        || (*e).edit_data_from_convergence as ::core::ffi::c_int != 0
    {
        return;
    }
    txp_engine_scan_file(engine, e);
    let mut changed: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    if !(*e).fs_data.is_null() {
        changed = find_diff(
            (*e).fs_data,
            (*(*e).edit_data).data as *const ::core::ffi::c_void,
            (*(*e).edit_data).len,
        );
        if changed == (*(*e).edit_data).len as ::core::ffi::c_int
            && (*(*e).fs_data).len == (*(*e).edit_data).len
        {
            changed = -(1 as ::core::ffi::c_int);
        }
    }
    tbuf_drop((*e).edit_data);
    (*e).edit_data = ::core::ptr::null_mut::<tbuf>();
    if changed >= 0 as ::core::ffi::c_int {
        txp_engine_notify_file_changes(engine, e, changed);
    }
}
static mut upd: merged_update = merged_update {
    valid: false,
    generation: 0,
    n: 0,
    cap: 0,
    paths: ::core::ptr::null::<*mut ::core::ffi::c_char>()
        as *mut *mut ::core::ffi::c_char,
    texts: ::core::ptr::null::<*mut ::core::ffi::c_char>()
        as *mut *mut ::core::ffi::c_char,
    lens: ::core::ptr::null::<size_t>() as *mut size_t,
};
unsafe extern "C" fn upd_set(
    mut path: *const ::core::ffi::c_char,
    mut text: *const ::core::ffi::c_char,
    mut len: size_t,
) {
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < upd.n {
        if strcmp(*upd.paths.offset(i as isize), path) == 0 as ::core::ffi::c_int {
            free(*upd.texts.offset(i as isize) as *mut ::core::ffi::c_void);
            let ref mut fresh3 = *upd.texts.offset(i as isize);
            *fresh3 = (if !text.is_null() {
                malloc(len.wrapping_add(1 as size_t))
            } else {
                NULL
            }) as *mut ::core::ffi::c_char;
            if !text.is_null() {
                memcpy(
                    *upd.texts.offset(i as isize) as *mut ::core::ffi::c_void,
                    text as *const ::core::ffi::c_void,
                    len,
                );
            }
            *upd.lens.offset(i as isize) = if !text.is_null() {
                len
            } else {
                SIZE_MAX as size_t
            };
            return;
        }
        i += 1;
    }
    if upd.n == upd.cap {
        upd.cap = if upd.cap != 0 {
            upd.cap * 2 as ::core::ffi::c_int
        } else {
            8 as ::core::ffi::c_int
        };
        upd.paths = realloc(
            upd.paths as *mut ::core::ffi::c_void,
            (::core::mem::size_of::<*mut ::core::ffi::c_char>() as size_t)
                .wrapping_mul(upd.cap as size_t),
        ) as *mut *mut ::core::ffi::c_char;
        upd.texts = realloc(
            upd.texts as *mut ::core::ffi::c_void,
            (::core::mem::size_of::<*mut ::core::ffi::c_char>() as size_t)
                .wrapping_mul(upd.cap as size_t),
        ) as *mut *mut ::core::ffi::c_char;
        upd.lens = realloc(
            upd.lens as *mut ::core::ffi::c_void,
            (::core::mem::size_of::<size_t>() as size_t).wrapping_mul(upd.cap as size_t),
        ) as *mut size_t;
        if upd.paths.is_null() || upd.texts.is_null() || upd.lens.is_null() {
            abort();
        }
    }
    let ref mut fresh4 = *upd.paths.offset(upd.n as isize);
    *fresh4 = strdup(path);
    let ref mut fresh5 = *upd.texts.offset(upd.n as isize);
    *fresh5 = (if !text.is_null() {
        malloc(len.wrapping_add(1 as size_t))
    } else {
        NULL
    }) as *mut ::core::ffi::c_char;
    if !text.is_null() {
        memcpy(
            *upd.texts.offset(upd.n as isize) as *mut ::core::ffi::c_void,
            text as *const ::core::ffi::c_void,
            len,
        );
    }
    *upd.lens.offset(upd.n as isize) = if !text.is_null() {
        len
    } else {
        SIZE_MAX as size_t
    };
    upd.n += 1;
}
unsafe extern "C" fn upd_clear() {
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < upd.n {
        free(*upd.paths.offset(i as isize) as *mut ::core::ffi::c_void);
        free(*upd.texts.offset(i as isize) as *mut ::core::ffi::c_void);
        i += 1;
    }
    upd.n = 0 as ::core::ffi::c_int;
    upd.valid = false_0 != 0;
}
static mut engine_started: bool = false;
/// Whether the last finished pass is the one on the screen.
unsafe fn can_convert_again() -> bool {
    current_seq != 0 && !last_complete.xdv.is_null()
}
/// Writes the PDF of the last finished pass again, with files that TeX itself did not read.
unsafe fn convert_again() {
    let mut s: snapshot = snapshot {
        xdv: tbuf_keep(last_complete.xdv),
        synctex: tbuf_keep(last_complete.synctex),
        log: tbuf_keep(last_complete.log),
        index: xdv_index_new(),
    };
    xdv_index_update(s.index, (*s.xdv).data, (*s.xdv).len);
    publish_or_defer(&raw mut s, true_0 != 0);
    snapshot_clear(&raw mut s);
}
unsafe extern "C" fn apply_update() {
    if engine.is_null() {
        let root_s = std::ffi::CStr::from_ptr(&raw const cfg.root as *const ::core::ffi::c_char)
            .to_string_lossy();
        let main_dir_s =
            std::ffi::CStr::from_ptr(&raw const cfg.main_dir as *const ::core::ffi::c_char)
                .to_string_lossy();
        crate::embedded_aux::set_project_paths(root_s.as_ref(), main_dir_s.as_ref());
        engine = txp_engine_new(
            &raw mut cfg.engine as *mut ::core::ffi::c_char,
            b"\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut cfg.tex_name as *mut ::core::ffi::c_char,
        );
    }
    // A package installed during the session: only a new engine process reads the new list.
    let trees_changed = crate::xetex_common_texlive_provider::texlive_refresh();
    txp_engine_begin_changes(engine);
    txp_engine_detect_changes(engine);
    let mut pending_files: Vec<(
        std::ffi::CString,
        String,
        bool,
        Option<(*const ::core::ffi::c_void, size_t)>,
    )> = Vec::new();
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < upd.n {
        let mut key: [::core::ffi::c_char; 4096] = [0; 4096];
        let mut canon: [::core::ffi::c_char; 4096] = [0; 4096];
        if !(*(*upd.paths.offset(i as isize)).offset(0 as ::core::ffi::c_int as isize)
            as ::core::ffi::c_int != '/' as i32)
        {
            canonical_path(
                *upd.paths.offset(i as isize),
                &raw mut canon as *mut ::core::ffi::c_char,
            );
            if vfs_key(
                &raw mut canon as *mut ::core::ffi::c_char,
                &raw mut key as *mut ::core::ffi::c_char,
            ) {
                let key_cstr = std::ffi::CStr::from_ptr(key.as_ptr());
                let key_str = key_cstr.to_string_lossy().into_owned();
                if *upd.lens.offset(i as isize) == SIZE_MAX as size_t {
                    AUX_ORIGINAL_BUFFERS.remove(&key_str);
                    pending_files.push((key_cstr.to_owned(), key_str, true, None));
                } else {
                    let original = std::slice::from_raw_parts(
                        *upd.texts.offset(i as isize) as *const u8,
                        *upd.lens.offset(i as isize),
                    );
                    let is_utf8 = match std::str::from_utf8(original) {
                        Ok(text) => {
                            AUX_ORIGINAL_BUFFERS.insert(key_str.clone(), text.to_string());
                            true
                        }
                        Err(_) => {
                            AUX_ORIGINAL_BUFFERS.remove(&key_str);
                            false
                        }
                    };
                    pending_files.push((
                        key_cstr.to_owned(),
                        key_str,
                        is_utf8,
                        Some((
                            *upd.texts.offset(i as isize) as *const ::core::ffi::c_void,
                            *upd.lens.offset(i as isize),
                        )),
                    ));
                }
            }
        }
        i += 1;
    }
    prepare_embedded_auxiliary_files();
    for (key_cstr, key_str, is_utf8, payload) in pending_files {
        if is_utf8 && AUX_GENERATED_FILES.contains(&key_str) {
            continue;
        }
        match payload {
            None => interpret_close(key_cstr.as_ptr()),
            Some((ptr, len)) => interpret_open(key_cstr.as_ptr(), ptr, len),
        }
    }
    for (key_str, text) in AUX_ORIGINAL_BUFFERS.iter() {
        if AUX_GENERATED_FILES.contains(key_str) {
            continue;
        }
        if let Ok(key_cstr) = std::ffi::CString::new(key_str.as_str()) {
            let e = filesystem_lookup(txp_engine_fs(engine), key_cstr.as_ptr());
            let needs_sync = e.is_null()
                || (*e).edit_data.is_null()
                || (*e).edit_data_from_convergence
                || std::slice::from_raw_parts((*(*e).edit_data).data, (*(*e).edit_data).len)
                    != text.as_bytes();
            if needs_sync {
                interpret_open(
                    key_cstr.as_ptr(),
                    text.as_ptr() as *const ::core::ffi::c_void,
                    text.len(),
                );
            }
        }
    }
    if engine_started
        && txp_engine_get_status(engine) as ::core::ffi::c_uint
            == DOC_TERMINATED as ::core::ffi::c_int as ::core::ffi::c_uint
        && index_styles_changed()
    {
        let (generated_indices, _) = collect_embedded_indices();
        let stale_indices: Vec<String> = AUX_GENERATED_INDICES
            .iter()
            .filter(|path| !generated_indices.contains_key(path.as_str()))
            .cloned()
            .collect();
        for (path, text) in &generated_indices {
            let text = crate::embedded_aux::file_bytes(text);
            if let Ok(key) = std::ffi::CString::new(path.as_str()) {
                interpret_open(key.as_ptr(), text.as_ptr().cast(), text.len());
                AUX_GENERATED_INDICES.insert(path.clone());
            }
        }
        for stale_ind in stale_indices {
            AUX_GENERATED_INDICES.remove(&stale_ind);
            if let Ok(key) = std::ffi::CString::new(stale_ind.as_str()) {
                interpret_close(key.as_ptr());
            }
        }
    }
    let mut changed: bool = txp_engine_end_changes(engine);
    if trees_changed && engine_started {
        txp_engine_restart(engine);
        changed = true;
    }
    generation = upd.generation;
    upd_clear();
    if changed as ::core::ffi::c_int != 0 || !engine_started {
        engine_started = true_0 != 0;
        current_seq = 0 as ::core::ffi::c_int;
        rerun_count = 0 as ::core::ffi::c_int;
        crash_retried = false_0 != 0;
        watchdog_killed = false_0 != 0;
        watchdog_reason = None;
        published_pages_this_pass = 0 as ::core::ffi::c_int;
        txp_engine_step(engine, true_0 != 0);
        generation_start_ms = now_ms();
        // The last full conversion of the previous generation must not delay the
        // first intermediate page of this one; the adaptive gap starts after it.
        last_publish_cost_ms = 0;
        page_progress.restart(generation_start_ms as i64);
        was_running = true_0 != 0;
    } else if txp_engine_get_status(engine) as ::core::ffi::c_uint
        == DOC_TERMINATED as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        // TeX need not run again for a picture whose size it did not read here.
        if can_convert_again() && pictures_changed() {
            convert_again();
            return;
        }
        let mut b: pbuf = pbuf {
            data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
            len: 0,
            cap: 0,
        };
        pbuf_printf(
            &raw mut b,
            b"{\"event\":\"idle\",\"generation\":%lld,\"seq\":%d}\0" as *const u8
                as *const ::core::ffi::c_char,
            generation,
            current_seq,
        );
        emit(&raw mut b);
        pbuf_free(&raw mut b);
    }
}
unsafe extern "C" fn handle_line(mut line: *const ::core::ffi::c_char, mut len: size_t) {
    let mut msg: *mut json = json_parse(line, len);
    if msg.is_null() {
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"protocol\0" as *const u8 as *const ::core::ffi::c_char,
            b"malformed request\0" as *const u8 as *const ::core::ffi::c_char,
        );
        return;
    }
    let mut op: *const ::core::ffi::c_char = json_string(
        json_get(msg, b"op\0" as *const u8 as *const ::core::ffi::c_char),
    );
    if op.is_null() {
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"protocol\0" as *const u8 as *const ::core::ffi::c_char,
            b"missing op\0" as *const u8 as *const ::core::ffi::c_char,
        );
    } else if strcmp(op, b"update\0" as *const u8 as *const ::core::ffi::c_char)
        == 0 as ::core::ffi::c_int
    {
        let mut g: ::core::ffi::c_double = 0 as ::core::ffi::c_int
            as ::core::ffi::c_double;
        json_number(
            json_get(msg, b"generation\0" as *const u8 as *const ::core::ffi::c_char),
            &raw mut g,
        );
        if g as ::core::ffi::c_longlong > upd.generation || !upd.valid {
            upd.generation = g as ::core::ffi::c_longlong;
        }
        let mut files: *mut json = json_get(
            msg,
            b"files\0" as *const u8 as *const ::core::ffi::c_char,
        );
        let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
        while !files.is_null()
            && (*files).type_0 as ::core::ffi::c_uint
                == JSON_ARRAY as ::core::ffi::c_int as ::core::ffi::c_uint
            && i < (*files).n
        {
            let mut path: *const ::core::ffi::c_char = json_string(
                json_get(
                    *(*files).items.offset(i as isize),
                    b"path\0" as *const u8 as *const ::core::ffi::c_char,
                ),
            );
            let mut text: *mut json = json_get(
                *(*files).items.offset(i as isize),
                b"text\0" as *const u8 as *const ::core::ffi::c_char,
            );
            if !path.is_null() && !text.is_null()
                && (*text).type_0 as ::core::ffi::c_uint
                    == JSON_STRING as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                upd_set(path, (*text).str_0, (*text).len);
            }
            i += 1;
        }
        let mut closed: *mut json = json_get(
            msg,
            b"closed\0" as *const u8 as *const ::core::ffi::c_char,
        );
        let mut i_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
        while !closed.is_null()
            && (*closed).type_0 as ::core::ffi::c_uint
                == JSON_ARRAY as ::core::ffi::c_int as ::core::ffi::c_uint
            && i_0 < (*closed).n
        {
            let mut path_0: *const ::core::ffi::c_char = json_string(
                *(*closed).items.offset(i_0 as isize),
            );
            if !path_0.is_null() {
                upd_set(path_0, ::core::ptr::null::<::core::ffi::c_char>(), 0 as size_t);
            }
            i_0 += 1;
        }
        upd.valid = true_0 != 0;
    } else if strcmp(op, b"release\0" as *const u8 as *const ::core::ffi::c_char)
        == 0 as ::core::ffi::c_int
    {
        let mut s: ::core::ffi::c_double = 0.;
        if json_number(
            json_get(msg, b"seq\0" as *const u8 as *const ::core::ffi::c_char),
            &raw mut s,
        ) {
            release(s as ::core::ffi::c_int);
        }
    } else if strcmp(op, b"quit\0" as *const u8 as *const ::core::ffi::c_char)
        == 0 as ::core::ffi::c_int
    {
        json_free(msg);
        if !engine.is_null() {
            txp_engine_free(engine);
        }
        exit(0 as ::core::ffi::c_int);
    } else {
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"protocol\0" as *const u8 as *const ::core::ffi::c_char,
            b"unknown op\0" as *const u8 as *const ::core::ffi::c_char,
        );
    }
    json_free(msg);
}
unsafe extern "C" fn log_finished(mut log: *const tbuf) -> bool {
    return contains(
        log,
        b"Output written on\0" as *const u8 as *const ::core::ffi::c_char,
    ) as ::core::ffi::c_int != 0
        || contains(
            log,
            b"No pages of output\0" as *const u8 as *const ::core::ffi::c_char,
        ) as ::core::ffi::c_int != 0;
}
unsafe extern "C" fn publish_or_defer(mut s: *mut snapshot, mut complete: bool) {
    if publish(s, complete, generation) {
        return;
    }
    snapshot_clear(&raw mut pending);
    pending = *s;
    memset(
        s as *mut ::core::ffi::c_void,
        0 as ::core::ffi::c_int,
        ::core::mem::size_of::<snapshot>() as size_t,
    );
    pending_valid = true_0 != 0;
    pending_complete = complete;
    pending_generation = generation;
}
unsafe extern "C" fn on_pass_end() {
    if txp_engine_take_barrier(engine) {
        fprintf(
            stderr,
            b"[driver] restarting engine after font barrier\n\0" as *const u8
                as *const ::core::ffi::c_char,
        );
        txp_engine_restart(engine);
        published_pages_this_pass = 0 as ::core::ffi::c_int;
        page_progress.restart(now_ms() as i64);
        was_running = true_0 != 0;
        return;
    }
    let mut log: *mut tbuf = txp_engine_log(engine);
    if watchdog_killed {
        let msg: *const ::core::ffi::c_char = match watchdog_reason {
            Some(crate::embedded_aux::GenerationBudgetExceeded::PageBudget) => {
                b"TeX exceeded the 5000-page preview limit (possible infinite loop). Edit the document to retry.\0"
                    as *const u8 as *const ::core::ffi::c_char
            }
            Some(crate::embedded_aux::GenerationBudgetExceeded::NoNewPage) => {
                b"TeX shipped no new page for 30 seconds (possible infinite loop). Edit the document to retry.\0"
                    as *const u8 as *const ::core::ffi::c_char
            }
            _ => {
                b"TeX made no progress for 20 seconds (possible infinite loop). Edit the document to retry.\0"
                    as *const u8 as *const ::core::ffi::c_char
            }
        };
        emit_failed(
            log,
            b"stuck\0" as *const u8 as *const ::core::ffi::c_char,
            msg,
        );
        return;
    }
    let mut finished: bool = log_finished(log);
    if !finished {
        if !crash_retried {
            crash_retried = true_0 != 0;
            fprintf(
                stderr,
                b"[driver] engine ended unexpectedly (status %d); restarting from scratch\n\0"
                    as *const u8 as *const ::core::ffi::c_char,
                txp_engine_last_status(engine),
            );
            txp_engine_restart(engine);
            published_pages_this_pass = 0 as ::core::ffi::c_int;
            page_progress.restart(now_ms() as i64);
            was_running = true_0 != 0;
            return;
        }
        // Whatever the next edit changes, it gets a new run.
        engine_started = false;
        emit_failed(
            log,
            b"crashed\0" as *const u8 as *const ::core::ffi::c_char,
            b"The embedded preview engine stopped unexpectedly.\0" as *const u8
                as *const ::core::ffi::c_char,
        );
        return;
    }
    let mut s: snapshot = snapshot {
        xdv: ::core::ptr::null_mut::<tbuf>(),
        synctex: ::core::ptr::null_mut::<tbuf>(),
        log: ::core::ptr::null_mut::<tbuf>(),
        index: ::core::ptr::null_mut::<xdv_index>(),
    };
    let (generated_indices, mut unserved_index_jobs) = collect_embedded_indices();
    if rerun_count >= MAX_RERUNS {
        let fs = txp_engine_fs(engine);
        for ind_path in generated_indices.keys() {
            let has_ind = std::ffi::CString::new(ind_path.as_str()).ok().is_some_and(|key| {
                let entry = filesystem_lookup(fs, key.as_ptr());
                !entry.is_null() && (!(*entry).edit_data.is_null() || !(*entry).fs_data.is_null())
            });
            if !has_ind {
                if let Some(job) = ind_path.strip_suffix(".ind") {
                    unserved_index_jobs.push(job.to_string());
                }
            }
        }
    }
    AUX_UNSERVED_WARNINGS.clear();
    if let Some(warning) = unserved_bibliographies() {
        AUX_UNSERVED_WARNINGS.push(warning);
    }
    if let Some(warning) = crate::preview_diagnostics::unserved_indices(unserved_index_jobs) {
        AUX_UNSERVED_WARNINGS.push(warning);
    }
    if let Some(warning) = unserved_glossaries() {
        AUX_UNSERVED_WARNINGS.push(warning);
    }
    if let Some(warning) = lualatex_fallback_warning() {
        AUX_UNSERVED_WARNINGS.push(warning);
    }
    snapshot_take(&raw mut s);
    let mut rerun: bool = false_0 != 0;
    if rerun_count < MAX_RERUNS && refresh_embedded_bibliography(&generated_indices) {
        rerun=true;rerun_count+=1;was_running=true;published_pages_this_pass=0;page_progress.restart(now_ms() as i64);
    }
    if !rerun && txp_engine_aux_dirty(engine) as ::core::ffi::c_int != 0
        && rerun_count < MAX_RERUNS
    {
        txp_engine_start_finishing(engine);
        rerun = txp_engine_finish_convergence(engine);
        if rerun {
            rerun_count += 1;
            was_running = true_0 != 0;
            published_pages_this_pass = 0 as ::core::ffi::c_int;
            page_progress.restart(now_ms() as i64);
        }
    }
    let mut pages: ::core::ffi::c_int = xdv_index_page_count(s.index);
    if pages == 0 as ::core::ffi::c_int {
        if !rerun {
            emit_failed(
                s.log,
                b"no_pages\0" as *const u8 as *const ::core::ffi::c_char,
                b"The document produced no pages.\0" as *const u8
                    as *const ::core::ffi::c_char,
            );
        }
        snapshot_clear(&raw mut s);
        return;
    }
    snapshot_clear(&raw mut last_complete);
    last_complete.xdv = tbuf_keep(s.xdv);
    last_complete.synctex = tbuf_keep(s.synctex);
    last_complete.log = tbuf_keep(s.log);
    last_complete.index = xdv_index_new();
    xdv_index_update(
        last_complete.index,
        (*last_complete.xdv).data,
        (*last_complete.xdv).len,
    );
    publish_or_defer(&raw mut s, !rerun);
    snapshot_clear(&raw mut s);
}
unsafe extern "C" fn maybe_publish_intermediate() {
    if rerun_count > 0 as ::core::ffi::c_int {
        return;
    }
    let mut pages: ::core::ffi::c_int = xdv_index_page_count(txp_engine_xdv(engine));
    if pages <= published_pages_this_pass {
        return;
    }
    let mut t: ::core::ffi::c_longlong = now_ms();
    if t - last_publish_ms
        < crate::embedded_aux::intermediate_publish_interval_ms(
            INTERMEDIATE_INTERVAL_MS as i64,
            last_publish_cost_ms as i64,
        ) as ::core::ffi::c_longlong
        || t - generation_start_ms < 120 as ::core::ffi::c_longlong
    {
        return;
    }
    if unreleased_count() >= MAX_UNRELEASED {
        return;
    }
    let mut s: snapshot = snapshot {
        xdv: ::core::ptr::null_mut::<tbuf>(),
        synctex: ::core::ptr::null_mut::<tbuf>(),
        log: ::core::ptr::null_mut::<tbuf>(),
        index: ::core::ptr::null_mut::<xdv_index>(),
    };
    snapshot_take(&raw mut s);
    published_pages_this_pass = pages;
    publish(&raw mut s, false_0 != 0, generation);
    snapshot_clear(&raw mut s);
}
unsafe extern "C" fn run_engine_slice() {
    let mut t0: ::core::ffi::c_longlong = now_ms();
    while txp_engine_get_status(engine) as ::core::ffi::c_uint
        == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        if !txp_engine_step(engine, false_0 != 0) {
            break;
        }
        if now_ms() - t0 > 25 as ::core::ffi::c_longlong {
            break;
        }
    }
    if txp_engine_get_status(engine) as ::core::ffi::c_uint
        == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        let idle_ms = txp_engine_idle_ms(engine) as i64;
        let pages = xdv_index_page_count(txp_engine_xdv(engine));
        let stalled_ms = page_progress.stalled_ms(pages, now_ms() as i64);
        if let Some(reason) = crate::embedded_aux::check_generation_budget(
            idle_ms,
            stalled_ms,
            pages,
            WATCHDOG_MS as i64,
            MAX_STALLED_MS as i64,
            MAX_GENERATION_PAGES,
        ) {
            let reason_str: *const ::core::ffi::c_char = match reason {
                crate::embedded_aux::GenerationBudgetExceeded::IdleTimeout => {
                    b"no engine progress\0" as *const u8 as *const ::core::ffi::c_char
                }
                crate::embedded_aux::GenerationBudgetExceeded::NoNewPage => {
                    b"no new page shipped\0" as *const u8 as *const ::core::ffi::c_char
                }
                crate::embedded_aux::GenerationBudgetExceeded::PageBudget => {
                    b"generation page budget exceeded\0" as *const u8 as *const ::core::ffi::c_char
                }
            };
            fprintf(
                stderr,
                b"[driver] watchdog: %s, killing\n\0" as *const u8 as *const ::core::ffi::c_char,
                reason_str,
            );
            watchdog_reason = Some(reason);
            watchdog_killed = true_0 != 0;
            txp_engine_kill_running(engine);
        } else {
            maybe_publish_intermediate();
        }
    }
    if was_running as ::core::ffi::c_int != 0
        && txp_engine_get_status(engine) as ::core::ffi::c_uint
            == DOC_TERMINATED as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        was_running = false_0 != 0;
        on_pass_end();
    }
}
unsafe extern "C" fn on_fatal_signal(mut sig: ::core::ffi::c_int) {
    signal(
        SIGTERM,
        ::core::mem::transmute::<
            ::libc::intptr_t,
            __sighandler_t,
        >(1 as ::core::ffi::c_int as ::libc::intptr_t),
    );
    kill(0 as __pid_t, SIGKILL);
    signal(sig, SIG_DFL);
    raise(sig);
}
unsafe extern "C" fn usage_error(mut msg: *const ::core::ffi::c_char) {
    emit_simple(
        b"error\0" as *const u8 as *const ::core::ffi::c_char,
        b"usage\0" as *const u8 as *const ::core::ffi::c_char,
        msg,
    );
    exit(2 as ::core::ffi::c_int);
}
unsafe extern "C" fn default_engine_path(mut out: *mut ::core::ffi::c_char) {
    let mut self_0: [::core::ffi::c_char; 4096] = [
        0 as ::core::ffi::c_int as ::core::ffi::c_char,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    let mut n: ssize_t = readlink(
        b"/proc/self/exe\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut self_0 as *mut ::core::ffi::c_char,
        (::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t)
            .wrapping_sub(1 as size_t),
    );
    if n > 0 as ssize_t {
        self_0[n as usize] = 0 as ::core::ffi::c_char;
    }
    let mut real: [::core::ffi::c_char; 4096] = [0; 4096];
    if self_0[0 as ::core::ffi::c_int as usize] as ::core::ffi::c_int != 0
        && !realpath(
                &raw mut self_0 as *mut ::core::ffi::c_char,
                &raw mut real as *mut ::core::ffi::c_char,
            )
            .is_null()
    {
        let mut slash: *mut ::core::ffi::c_char = strrchr(
            &raw mut real as *mut ::core::ffi::c_char,
            '/' as i32,
        );
        if !slash.is_null() {
            *slash = 0 as ::core::ffi::c_char;
        }
        snprintf(
            out as *mut ::core::ffi::c_char,
            PATH_MAX as size_t,
            b"%s/pitex-preview-xetex\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut real as *mut ::core::ffi::c_char,
        );
    } else {
        snprintf(
            out as *mut ::core::ffi::c_char,
            PATH_MAX as size_t,
            b"pitex-preview-xetex\0" as *const u8 as *const ::core::ffi::c_char,
        );
    };
}
unsafe fn main_0(
    mut argc: ::core::ffi::c_int,
    mut argv: *mut *mut ::core::ffi::c_char,
) -> ::core::ffi::c_int {
    signal(
        SIGPIPE,
        ::core::mem::transmute::<
            ::libc::intptr_t,
            __sighandler_t,
        >(1 as ::core::ffi::c_int as ::libc::intptr_t),
    );
    if getpgrp() == getpid() {
        let mut sa: sigaction = sigaction {
            __sigaction_handler: C2RustUnnamed_9 {
                sa_handler: None,
            },
            sa_mask: __sigset_t { __val: [0; 16] },
            sa_flags: 0,
            sa_restorer: None,
        };
        memset(
            &raw mut sa as *mut ::core::ffi::c_void,
            0 as ::core::ffi::c_int,
            ::core::mem::size_of::<sigaction>() as size_t,
        );
        sa.__sigaction_handler.sa_handler = Some(
            on_fatal_signal as unsafe extern "C" fn(::core::ffi::c_int) -> (),
        ) as __sighandler_t;
        sa.sa_flags = SA_RESETHAND as ::core::ffi::c_int;
        let fatal: [::core::ffi::c_int; 8] = [
            SIGTERM,
            SIGHUP,
            SIGINT,
            SIGABRT,
            SIGSEGV,
            SIGBUS,
            SIGILL,
            SIGFPE,
        ];
        let mut i: size_t = 0 as size_t;
        while i
            < (::core::mem::size_of::<[::core::ffi::c_int; 8]>() as usize)
                .wrapping_div(::core::mem::size_of::<::core::ffi::c_int>() as usize)
        {
            sigaction(
                fatal[i as usize],
                &raw mut sa,
                ::core::ptr::null_mut::<sigaction>(),
            );
            i = i.wrapping_add(1);
        }
    }
    prctl(PR_SET_PDEATHSIG, SIGTERM);
    let mut root: *const ::core::ffi::c_char = ::core::ptr::null::<
        ::core::ffi::c_char,
    >();
    let mut main_rel: *const ::core::ffi::c_char = ::core::ptr::null::<
        ::core::ffi::c_char,
    >();
    let mut out: *const ::core::ffi::c_char = ::core::ptr::null::<::core::ffi::c_char>();
    let mut eng: *const ::core::ffi::c_char = ::core::ptr::null::<::core::ffi::c_char>();
    let mut cache: *const ::core::ffi::c_char = ::core::ptr::null::<
        ::core::ffi::c_char,
    >();
    let mut i_0: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
    while i_0 < argc {
        if strcmp(
            *argv.offset(i_0 as isize),
            b"--root\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 && (i_0 + 1 as ::core::ffi::c_int) < argc
        {
            i_0 += 1;
            root = *argv.offset(i_0 as isize);
        } else if strcmp(
            *argv.offset(i_0 as isize),
            b"--main\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 && (i_0 + 1 as ::core::ffi::c_int) < argc
        {
            i_0 += 1;
            main_rel = *argv.offset(i_0 as isize);
        } else if strcmp(
            *argv.offset(i_0 as isize),
            b"--out\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 && (i_0 + 1 as ::core::ffi::c_int) < argc
        {
            i_0 += 1;
            out = *argv.offset(i_0 as isize);
        } else if strcmp(
            *argv.offset(i_0 as isize),
            b"--engine\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 && (i_0 + 1 as ::core::ffi::c_int) < argc
        {
            i_0 += 1;
            eng = *argv.offset(i_0 as isize);
        } else if strcmp(
            *argv.offset(i_0 as isize),
            b"--cache\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 && (i_0 + 1 as ::core::ffi::c_int) < argc
        {
            i_0 += 1;
            cache = *argv.offset(i_0 as isize);
        } else if strcmp(
            *argv.offset(i_0 as isize),
            b"--version\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0
        {
            printf(
                b"pitex-preview 1 (TeXpresso e8df7709077b-derived engine)\n\0"
                    as *const u8 as *const ::core::ffi::c_char,
            );
            return 0 as ::core::ffi::c_int;
        } else {
            usage_error(
                b"usage: pitex-preview --root DIR --main REL --out DIR [--engine PATH] [--cache DIR]\0"
                    as *const u8 as *const ::core::ffi::c_char,
            );
        }
        i_0 += 1;
    }
    if root.is_null() || main_rel.is_null() || out.is_null() {
        usage_error(
            b"--root, --main and --out are required\0" as *const u8
                as *const ::core::ffi::c_char,
        );
    }
    if realpath(root, &raw mut cfg.root as *mut ::core::ffi::c_char).is_null() {
        usage_error(
            b"project root does not exist\0" as *const u8 as *const ::core::ffi::c_char,
        );
    }
    if realpath(out, &raw mut cfg.out as *mut ::core::ffi::c_char).is_null() {
        usage_error(
            b"output directory does not exist\0" as *const u8
                as *const ::core::ffi::c_char,
        );
    }
    let main_rel_str = std::ffi::CStr::from_ptr(main_rel).to_string_lossy();
    if !crate::embedded_aux::is_valid_relative_main(main_rel_str.as_ref()) {
        usage_error(
            b"--main must be relative to --root\0" as *const u8
                as *const ::core::ffi::c_char,
        );
    }
    let mut main_abs: [::core::ffi::c_char; 4096] = [0; 4096];
    snprintf(
        &raw mut main_abs as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/%s\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.root as *mut ::core::ffi::c_char,
        main_rel,
    );
    let mut main_real: [::core::ffi::c_char; 4096] = [0; 4096];
    if realpath(
            &raw mut main_abs as *mut ::core::ffi::c_char,
            &raw mut main_real as *mut ::core::ffi::c_char,
        )
        .is_null()
    {
        usage_error(
            b"main document does not exist\0" as *const u8 as *const ::core::ffi::c_char,
        );
    }
    let root_real_str = std::ffi::CStr::from_ptr(&raw const cfg.root as *const ::core::ffi::c_char)
        .to_string_lossy();
    let main_real_str =
        std::ffi::CStr::from_ptr(&raw const main_real as *const ::core::ffi::c_char)
            .to_string_lossy();
    if !crate::embedded_aux::is_contained_in_root(root_real_str.as_ref(), main_real_str.as_ref()) {
        usage_error(
            b"--main must be relative to --root\0" as *const u8
                as *const ::core::ffi::c_char,
        );
    }
    snprintf(
        &raw mut cfg.main_dir as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut main_real as *mut ::core::ffi::c_char,
    );
    let mut slash: *mut ::core::ffi::c_char = strrchr(
        &raw mut cfg.main_dir as *mut ::core::ffi::c_char,
        '/' as i32,
    );
    *slash = 0 as ::core::ffi::c_char;
    snprintf(
        &raw mut cfg.tex_name as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 256]>() as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        slash.offset(1 as ::core::ffi::c_int as isize),
    );
    snprintf(
        &raw mut cfg.job as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 256]>() as size_t,
        b"%s\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.tex_name as *mut ::core::ffi::c_char,
    );
    let mut dot: *mut ::core::ffi::c_char = strrchr(
        &raw mut cfg.job as *mut ::core::ffi::c_char,
        '.' as i32,
    );
    if !dot.is_null() {
        *dot = 0 as ::core::ffi::c_char;
    }
    if !eng.is_null() {
        snprintf(
            &raw mut cfg.engine as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
            b"%s\0" as *const u8 as *const ::core::ffi::c_char,
            eng,
        );
    } else {
        default_engine_path(&raw mut cfg.engine as *mut ::core::ffi::c_char);
    }
    if access(&raw mut cfg.engine as *mut ::core::ffi::c_char, X_OK)
        != 0 as ::core::ffi::c_int
    {
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"no_engine\0" as *const u8 as *const ::core::ffi::c_char,
            b"pitex-preview-xetex helper not found\0" as *const u8
                as *const ::core::ffi::c_char,
        );
        return 2 as ::core::ffi::c_int;
    }
    if !cache.is_null() {
        setenv(
            b"PITEX_PREVIEW_CACHE\0" as *const u8 as *const ::core::ffi::c_char,
            cache,
            1 as ::core::ffi::c_int,
        );
    }
    let mut logpath: [::core::ffi::c_char; 4096] = [0; 4096];
    snprintf(
        &raw mut logpath as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 4096]>() as size_t,
        b"%s/driver.log\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut cfg.out as *mut ::core::ffi::c_char,
    );
    log_fd = open(
        &raw mut logpath as *mut ::core::ffi::c_char,
        O_WRONLY | O_CREAT | O_APPEND | O_TRUNC,
        0o600 as ::core::ffi::c_int,
    );
    if log_fd >= 0 as ::core::ffi::c_int {
        dup2(log_fd, STDERR_FILENO);
    }
    if chdir(&raw mut cfg.main_dir as *mut ::core::ffi::c_char)
        != 0 as ::core::ffi::c_int
    {
        usage_error(
            b"cannot enter the main document directory\0" as *const u8
                as *const ::core::ffi::c_char,
        );
    }
    let document = std::ffi::CStr::from_ptr(cfg.tex_name.as_ptr());
    let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(document.to_bytes());
    REQUESTED_PREVIEW_PROGRAM = std::env::var("PITEX_PREVIEW_PROGRAM").ok();
    std::env::set_var("PITEX_PREVIEW_PROGRAM", pitex_preview_engine::select_program(Some(path)));
    if !texlive_available() {
        emit_simple(
            b"error\0" as *const u8 as *const ::core::ffi::c_char,
            b"no_tex\0" as *const u8 as *const ::core::ffi::c_char,
            b"No TeX Live installation found (kpsewhich must be on PATH).\0" as *const u8
                as *const ::core::ffi::c_char,
        );
        return 2 as ::core::ffi::c_int;
    }
    let folder = |path: *const ::core::ffi::c_char| {
        std::path::PathBuf::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(
            std::ffi::CStr::from_ptr(path).to_bytes(),
        ))
    };
    crate::mktexpk::set_folders(folder(cfg.main_dir.as_ptr()), folder(cfg.out.as_ptr()));
    crate::epstopdf::set_folder(std::env::var_os("PITEX_PREVIEW_CACHE").map_or_else(|| folder(cfg.out.as_ptr()), Into::into));
    writer = xdv2pdf_new(xdv_resolver {
        env: NULL,
        load: Some(
            resolve_for_writer
                as unsafe extern "C" fn(
                    *mut ::core::ffi::c_void,
                    *const ::core::ffi::c_char,
                    xdv_res_kind,
                ) -> *mut tbuf,
        ),
    });
    emit_simple(
        b"ready\0" as *const u8 as *const ::core::ffi::c_char,
        ::core::ptr::null::<::core::ffi::c_char>(),
        ::core::ptr::null::<::core::ffi::c_char>(),
    );
    let mut in_0: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    loop {
        let mut fds: [pollfd; 2] = [pollfd {
            fd: 0,
            events: 0,
            revents: 0,
        }; 2];
        let mut nfds: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
        fds[0 as ::core::ffi::c_int as usize].fd = STDIN_FILENO;
        fds[0 as ::core::ffi::c_int as usize].events = POLLIN as ::core::ffi::c_short;
        let mut efd: ::core::ffi::c_int = if !engine.is_null()
            && txp_engine_get_status(engine) as ::core::ffi::c_uint
                == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint
        {
            txp_engine_fd(engine)
        } else {
            -(1 as ::core::ffi::c_int)
        };
        if efd >= 0 as ::core::ffi::c_int {
            fds[1 as ::core::ffi::c_int as usize].fd = efd;
            fds[1 as ::core::ffi::c_int as usize].events = POLLIN
                as ::core::ffi::c_short;
            nfds = 2 as ::core::ffi::c_int;
        }
        let mut timeout: ::core::ffi::c_int = if efd >= 0 as ::core::ffi::c_int {
            50 as ::core::ffi::c_int
        } else if crate::mktexpk::working() || crate::epstopdf::working() {
            200 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
        let mut r: ::core::ffi::c_int = poll(
            &raw mut fds as *mut pollfd,
            nfds as nfds_t,
            if upd.valid as ::core::ffi::c_int != 0
                || was_running as ::core::ffi::c_int != 0 && efd < 0 as ::core::ffi::c_int
                || efd >= 0 as ::core::ffi::c_int && txp_engine_has_buffered_query(engine)
            {
                0 as ::core::ffi::c_int
            } else {
                timeout
            },
        );
        if r < 0 as ::core::ffi::c_int && *__errno_location() != EINTR {
            break;
        }
        if r > 0 as ::core::ffi::c_int
            && fds[0 as ::core::ffi::c_int as usize].revents as ::core::ffi::c_int
                & (POLLIN | POLLHUP | POLLERR) != 0
        {
            let mut buf: [::core::ffi::c_char; 65536] = [0; 65536];
            let mut n: ssize_t = read(
                STDIN_FILENO,
                &raw mut buf as *mut ::core::ffi::c_char as *mut ::core::ffi::c_void,
                ::core::mem::size_of::<[::core::ffi::c_char; 65536]>() as size_t,
            );
            if n == 0 as ssize_t
                || n < 0 as ssize_t && *__errno_location() != EINTR
                    && *__errno_location() != EAGAIN
            {
                break;
            }
            if n > 0 as ssize_t {
                pbuf_append(
                    &raw mut in_0,
                    &raw mut buf as *mut ::core::ffi::c_char
                        as *const ::core::ffi::c_void,
                    n as size_t,
                );
                let mut start: size_t = 0 as size_t;
                let mut i_1: size_t = 0 as size_t;
                while i_1 < in_0.len {
                    if *in_0.data.offset(i_1 as isize) as ::core::ffi::c_int
                        == '\n' as i32
                    {
                        if i_1 > start {
                            handle_line(
                                (in_0.data as *mut ::core::ffi::c_char)
                                    .offset(start as isize),
                                i_1.wrapping_sub(start),
                            );
                        }
                        start = i_1.wrapping_add(1 as size_t);
                    }
                    i_1 = i_1.wrapping_add(1);
                }
                memmove(
                    in_0.data as *mut ::core::ffi::c_void,
                    in_0.data.offset(start as isize) as *const ::core::ffi::c_void,
                    in_0.len.wrapping_sub(start),
                );
                in_0.len = in_0.len.wrapping_sub(start);
                let mut p: pollfd = pollfd {
                    fd: STDIN_FILENO,
                    events: POLLIN as ::core::ffi::c_short,
                    revents: 0 as ::core::ffi::c_short,
                };
                if poll(&raw mut p, 1 as nfds_t, 0 as ::core::ffi::c_int)
                    > 0 as ::core::ffi::c_int
                    && p.revents as ::core::ffi::c_int & POLLIN != 0
                {
                    continue;
                }
            }
        }
        if upd.valid {
            apply_update();
        }
        if !engine.is_null()
            && (was_running as ::core::ffi::c_int != 0
                || txp_engine_get_status(engine) as ::core::ffi::c_uint
                    == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint)
        {
            was_running = was_running as ::core::ffi::c_int != 0
                || txp_engine_get_status(engine) as ::core::ffi::c_uint
                    == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint;
            run_engine_slice();
        }
        // Fonts and figures made since the last conversion. A running pass converts with them at its end.
        if (crate::mktexpk::take_made() | crate::epstopdf::take_made())
            && txp_engine_get_status(engine) as ::core::ffi::c_uint
                == DOC_TERMINATED as ::core::ffi::c_int as ::core::ffi::c_uint
            && can_convert_again()
        {
            convert_again();
        }
    }
    if !engine.is_null() {
        txp_engine_free(engine);
    }
    return 0 as ::core::ffi::c_int;
}
pub const PATH_MAX: ::core::ffi::c_int = 4096 as ::core::ffi::c_int;
pub fn main() {
    let mut args_strings: Vec<Vec<u8>> = pitex_preview_engine::c_arg_strings();
    let mut args_ptrs: Vec<*mut ::core::ffi::c_char> = args_strings
        .iter_mut()
        .map(|arg| arg.as_mut_ptr() as *mut ::core::ffi::c_char)
        .chain(::core::iter::once(::core::ptr::null_mut()))
        .collect();
    unsafe {
        ::std::process::exit(
            main_0(
                (args_ptrs.len() - 1) as ::core::ffi::c_int,
                args_ptrs.as_mut_ptr() as *mut *mut ::core::ffi::c_char,
            ) as i32,
        )
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn fileentry_layout_matches_across_driver_modules() {
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_engine_tex::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_fs::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_state::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, saved),
            ::core::mem::offset_of!(crate::driver_engine_tex::fileentry_s, saved)
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, seen),
            ::core::mem::offset_of!(crate::driver_engine_tex::fileentry_s, seen)
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, seen),
            ::core::mem::offset_of!(crate::driver_fs::fileentry_s, seen)
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, seen),
            ::core::mem::offset_of!(crate::driver_state::fileentry_s, seen)
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, debug_rollback_invalidation),
            ::core::mem::offset_of!(
                crate::driver_engine_tex::fileentry_s,
                debug_rollback_invalidation
            )
        );
    }
}
