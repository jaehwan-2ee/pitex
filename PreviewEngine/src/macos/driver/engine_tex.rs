/*
 * MIT License
 *
 * Copyright (c) 2023 Frédéric Bour <frederic.bour@lakaban.net>
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to
 * deal in the Software without restriction, including without limitation the
 * rights to use, copy, modify, merge, publish, distribute, sublicense, and/or
 * sell copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in
 * all copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
 * FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
 * IN THE SOFTWARE.
 */
// Translated from driver/engine_tex.c with C2Rust 0.22.1.
extern "C" {
    pub type __sFILEX;
    pub type channel_s;
    pub type filesystem_s;
    pub type log_s;
    pub type xdv_index;
    fn waitpid(_: pid_t, _: *mut ::core::ffi::c_int, _: ::core::ffi::c_int) -> pid_t;
    fn calloc(__count: size_t, __size: size_t) -> *mut ::core::ffi::c_void;
    fn free(_: *mut ::core::ffi::c_void);
    fn abort() -> !;
    fn setenv(
        __name: *const ::core::ffi::c_char,
        __value: *const ::core::ffi::c_char,
        __overwrite: ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn _exit(_: ::core::ffi::c_int) -> !;
    fn close(_: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn dup2(_: ::core::ffi::c_int, _: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn execv(
        __path: *const ::core::ffi::c_char,
        __argv: *const *mut ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    fn fork() -> pid_t;
    fn memcmp(
        __s1: *const ::core::ffi::c_void,
        __s2: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> ::core::ffi::c_int;
    fn memcpy(
        __dst: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn memmove(
        __dst: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __len: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn memset(
        __b: *mut ::core::ffi::c_void,
        __c: ::core::ffi::c_int,
        __len: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn strcmp(
        __s1: *const ::core::ffi::c_char,
        __s2: *const ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    fn strlen(__s: *const ::core::ffi::c_char) -> size_t;
    fn strrchr(
        __s: *const ::core::ffi::c_char,
        __c: ::core::ffi::c_int,
    ) -> *mut ::core::ffi::c_char;
    fn strdup(__s1: *const ::core::ffi::c_char) -> *mut ::core::ffi::c_char;
    fn fcntl(_: ::core::ffi::c_int, _: ::core::ffi::c_int, ...) -> ::core::ffi::c_int;
    fn __error() -> *mut ::core::ffi::c_int;
    fn clock_gettime(__clock_id: clockid_t, __tp: *mut timespec) -> ::core::ffi::c_int;
    fn stat(_: *const ::core::ffi::c_char, _: *mut stat) -> ::core::ffi::c_int;
    fn socketpair(
        _: ::core::ffi::c_int,
        _: ::core::ffi::c_int,
        _: ::core::ffi::c_int,
        _: *mut ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn kill(_: pid_t, _: ::core::ffi::c_int) -> ::core::ffi::c_int;
    static mut __stderrp: *mut FILE;
    fn fprintf(_: *mut FILE, _: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    fn perror(_: *const ::core::ffi::c_char);
    fn snprintf(
        __str: *mut ::core::ffi::c_char,
        __size: size_t,
        __format: *const ::core::ffi::c_char,
        ...
    ) -> ::core::ffi::c_int;
    fn print_backtrace();
    fn channel_new() -> *mut channel_t;
    fn channel_free(c: *mut channel_t);
    fn channel_handshake(c: *mut channel_t, fd: ::core::ffi::c_int) -> bool;
    fn channel_has_pending_query(
        t: *mut channel_t,
        fd: ::core::ffi::c_int,
        timeout: ::core::ffi::c_int,
    ) -> bool;
    fn channel_peek_query(t: *mut channel_t, fd: ::core::ffi::c_int) -> query;
    fn channel_read_query(t: *mut channel_t, fd: ::core::ffi::c_int, r: *mut query_t) -> bool;
    fn channel_write_ask(t: *mut channel_t, fd: ::core::ffi::c_int, a: *mut ask_t);
    fn channel_write_answer(t: *mut channel_t, fd: ::core::ffi::c_int, a: *mut answer_t);
    fn channel_get_buffer(t: *mut channel_t, n: size_t) -> *mut ::core::ffi::c_void;
    fn channel_flush(t: *mut channel_t, fd: ::core::ffi::c_int);
    fn channel_reset(t: *mut channel_t);
    fn tbuf_new(cap: size_t) -> *mut tbuf;
    fn tbuf_from_copy(data: *const ::core::ffi::c_void, len: size_t) -> *mut tbuf;
    fn tbuf_read_file(path: *const ::core::ffi::c_char) -> *mut tbuf;
    fn tbuf_drop(b: *mut tbuf);
    fn tbuf_keep(b: *mut tbuf) -> *mut tbuf;
    fn tbuf_append(b: *mut tbuf, data: *const ::core::ffi::c_void, len: size_t);
    fn state_init(st: *mut state_t);
    fn filesystem_new() -> *mut filesystem_t;
    fn filesystem_free(fs: *mut filesystem_t);
    fn filesystem_lookup_or_create(
        fs: *mut filesystem_t,
        path: *const ::core::ffi::c_char,
    ) -> *mut fileentry_t;
    fn filesystem_lookup(
        fs: *mut filesystem_t,
        path: *const ::core::ffi::c_char,
    ) -> *mut fileentry_t;
    fn filesystem_scan(fs: *mut filesystem_t, index: *mut ::core::ffi::c_int) -> *mut fileentry_t;
    fn log_new() -> *mut log_t;
    fn log_free(log: *mut log_t);
    fn log_snapshot(log: *mut log_t) -> mark_t;
    fn log_rollback(log: *mut log_t, snapshot: mark_t);
    fn log_fileentry(log: *mut log_t, entry: *mut fileentry_t);
    fn log_filecell(log: *mut log_t, cell: *mut filecell_t);
    fn stat_same(st1: *mut stat, st2: *mut stat) -> bool;
    fn xdv_index_new() -> *mut xdv_index;
    fn xdv_index_free(x: *mut xdv_index);
    fn xdv_index_reset(x: *mut xdv_index);
    fn xdv_index_update(x: *mut xdv_index, data: *const ::core::ffi::c_uchar, len: size_t);
    fn xdv_index_output_started(x: *const xdv_index) -> bool;
}
pub type __uint16_t = u16;
pub type __int32_t = i32;
pub type __uint32_t = u32;
pub type __int64_t = i64;
pub type __uint64_t = u64;
pub type __darwin_size_t = usize;
pub type __darwin_ssize_t = isize;
pub type __darwin_time_t = ::core::ffi::c_long;
pub type __darwin_blkcnt_t = __int64_t;
pub type __darwin_blksize_t = __int32_t;
pub type __darwin_dev_t = __int32_t;
pub type __darwin_gid_t = __uint32_t;
pub type __darwin_ino64_t = __uint64_t;
pub type __darwin_mode_t = __uint16_t;
pub type __darwin_off_t = __int64_t;
pub type __darwin_pid_t = __int32_t;
pub type __darwin_uid_t = __uint32_t;
pub type pid_t = __darwin_pid_t;
pub type size_t = __darwin_size_t;
pub type uid_t = __darwin_uid_t;
pub type uint32_t = u32;
pub type dev_t = __darwin_dev_t;
pub type mode_t = __darwin_mode_t;
pub type ssize_t = __darwin_ssize_t;
pub type gid_t = __darwin_gid_t;
pub type off_t = __darwin_off_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct timespec {
    pub tv_sec: __darwin_time_t,
    pub tv_nsec: ::core::ffi::c_long,
}
pub type clockid_t = ::core::ffi::c_uint;
pub const _CLOCK_THREAD_CPUTIME_ID: clockid_t = 16;
pub const _CLOCK_PROCESS_CPUTIME_ID: clockid_t = 12;
pub const _CLOCK_UPTIME_RAW_APPROX: clockid_t = 9;
pub const _CLOCK_UPTIME_RAW: clockid_t = 8;
pub const _CLOCK_MONOTONIC_RAW_APPROX: clockid_t = 5;
pub const _CLOCK_MONOTONIC_RAW: clockid_t = 4;
pub const _CLOCK_MONOTONIC: clockid_t = 6;
pub const _CLOCK_REALTIME: clockid_t = 0;
pub type blkcnt_t = __darwin_blkcnt_t;
pub type blksize_t = __darwin_blksize_t;
pub type nlink_t = __uint16_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct stat {
    pub st_dev: dev_t,
    pub st_mode: mode_t,
    pub st_nlink: nlink_t,
    pub st_ino: __darwin_ino64_t,
    pub st_uid: uid_t,
    pub st_gid: gid_t,
    pub st_rdev: dev_t,
    pub st_atimespec: timespec,
    pub st_mtimespec: timespec,
    pub st_ctimespec: timespec,
    pub st_birthtimespec: timespec,
    pub st_size: off_t,
    pub st_blocks: blkcnt_t,
    pub st_blksize: blksize_t,
    pub st_flags: __uint32_t,
    pub st_gen: __uint32_t,
    pub st_lspare: __int32_t,
    pub st_qspare: [__int64_t; 2],
}
pub type fpos_t = __darwin_off_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct __sbuf {
    pub _base: *mut ::core::ffi::c_uchar,
    pub _size: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct __sFILE {
    pub _p: *mut ::core::ffi::c_uchar,
    pub _r: ::core::ffi::c_int,
    pub _w: ::core::ffi::c_int,
    pub _flags: ::core::ffi::c_short,
    pub _file: ::core::ffi::c_short,
    pub _bf: __sbuf,
    pub _lbfsize: ::core::ffi::c_int,
    pub _cookie: *mut ::core::ffi::c_void,
    pub _close: Option<unsafe extern "C" fn(*mut ::core::ffi::c_void) -> ::core::ffi::c_int>,
    pub _read: Option<
        unsafe extern "C" fn(
            *mut ::core::ffi::c_void,
            *mut ::core::ffi::c_char,
            ::core::ffi::c_int,
        ) -> ::core::ffi::c_int,
    >,
    pub _seek: Option<
        unsafe extern "C" fn(*mut ::core::ffi::c_void, fpos_t, ::core::ffi::c_int) -> fpos_t,
    >,
    pub _write: Option<
        unsafe extern "C" fn(
            *mut ::core::ffi::c_void,
            *const ::core::ffi::c_char,
            ::core::ffi::c_int,
        ) -> ::core::ffi::c_int,
    >,
    pub _ub: __sbuf,
    pub _extra: *mut __sFILEX,
    pub _ur: ::core::ffi::c_int,
    pub _ubuf: [::core::ffi::c_uchar; 3],
    pub _nbuf: [::core::ffi::c_uchar; 1],
    pub _lb: __sbuf,
    pub _blksize: ::core::ffi::c_int,
    pub _offset: fpos_t,
}
pub type FILE = __sFILE;
pub type channel_t = channel_s;
pub type file_id = ::core::ffi::c_int;
pub type query = ::core::ffi::c_uint;
pub const Q_FNTB: query = 1112821318;
pub const Q_CHLD: query = 1145849923;
pub const Q_SPIC: query = 1128878163;
pub const Q_GPIC: query = 1128878151;
pub const Q_SEEN: query = 1313162579;
pub const Q_MTIM: query = 1296651341;
pub const Q_SIZE: query = 1163544915;
pub const Q_CLOS: query = 1397705795;
pub const Q_APND: query = 1145983041;
pub const Q_READ: query = 1145128274;
pub const Q_OPWR: query = 1381453903;
pub const Q_OPRD: query = 1146245199;
pub type txp_file_kind = ::core::ffi::c_uint;
pub const TXP_KIND_OTHER: txp_file_kind = 1380471887;
pub const TXP_KIND_VF: txp_file_kind = 18006;
pub const TXP_KIND_TYPE1: txp_file_kind = 827349332;
pub const TXP_KIND_TRUE_TYPE: txp_file_kind = 4609108;
pub const TXP_KIND_TFM: txp_file_kind = 5064276;
pub const TXP_KIND_TEX_PS_HEADER: txp_file_kind = 1213419604;
pub const TXP_KIND_TEX: txp_file_kind = 5784916;
pub const TXP_KIND_PRIMARY: txp_file_kind = 1296650832;
pub const TXP_KIND_SFD: txp_file_kind = 4474451;
pub const TXP_KIND_PROGRAM_DATA: txp_file_kind = 1413563472;
pub const TXP_KIND_PK: txp_file_kind = 19280;
pub const TXP_KIND_PICT: txp_file_kind = 1413695824;
pub const TXP_KIND_OVF: txp_file_kind = 4609615;
pub const TXP_KIND_OPEN_TYPE: txp_file_kind = 4609103;
pub const TXP_KIND_OFM: txp_file_kind = 5064271;
pub const TXP_KIND_MISC_FONTS: txp_file_kind = 1414415949;
pub const TXP_KIND_FONT_MAP: txp_file_kind = 1346456902;
pub const TXP_KIND_FORMAT: txp_file_kind = 1414353478;
pub const TXP_KIND_ENC: txp_file_kind = 4410949;
pub const TXP_KIND_CNF: txp_file_kind = 4607555;
pub const TXP_KIND_CMAP: txp_file_kind = 1346456899;
pub const TXP_KIND_BST: txp_file_kind = 5526338;
pub const TXP_KIND_BIB: txp_file_kind = 4344130;
pub const TXP_KIND_AFM: txp_file_kind = 5064257;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pic_cache {
    pub type_0: ::core::ffi::c_int,
    pub page: ::core::ffi::c_int,
    pub bounds: [::core::ffi::c_float; 4],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct query_t {
    pub time: ::core::ffi::c_int,
    pub tag: query,
    pub c2rust_unnamed: C2RustUnnamed,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed {
    pub open: C2RustUnnamed_9,
    pub read: C2RustUnnamed_8,
    pub apnd: C2RustUnnamed_7,
    pub clos: C2RustUnnamed_6,
    pub size: C2RustUnnamed_5,
    pub mtim: C2RustUnnamed_4,
    pub seen: C2RustUnnamed_3,
    pub chld: C2RustUnnamed_2,
    pub gpic: C2RustUnnamed_1,
    pub spic: C2RustUnnamed_0,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_0 {
    pub path: *mut ::core::ffi::c_char,
    pub cache: pic_cache,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_1 {
    pub path: *mut ::core::ffi::c_char,
    pub type_0: ::core::ffi::c_int,
    pub page: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_2 {
    pub fd: ::core::ffi::c_int,
    pub pid: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_3 {
    pub fid: file_id,
    pub pos: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_4 {
    pub fid: file_id,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_5 {
    pub fid: file_id,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_6 {
    pub fid: file_id,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_7 {
    pub fid: file_id,
    pub size: ::core::ffi::c_int,
    pub buf: *mut ::core::ffi::c_char,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_8 {
    pub fid: file_id,
    pub pos: ::core::ffi::c_int,
    pub size: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_9 {
    pub fid: file_id,
    pub path: *mut ::core::ffi::c_char,
    pub kind: txp_file_kind,
}
pub type answer = ::core::ffi::c_uint;
pub const A_GPIC: answer = 1128878151;
pub const A_OPEN: answer = 1313165391;
pub const A_FORK: answer = 1263685446;
pub const A_READ: answer = 1145128274;
pub const A_MTIM: answer = 1296651341;
pub const A_SIZE: answer = 1163544915;
pub const A_PASS: answer = 1397965136;
pub const A_DONE: answer = 1162760004;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct answer_t {
    pub tag: answer,
    pub c2rust_unnamed: C2RustUnnamed_10,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed_10 {
    pub size: C2RustUnnamed_15,
    pub mtim: C2RustUnnamed_14,
    pub read: C2RustUnnamed_13,
    pub open: C2RustUnnamed_12,
    pub gpic: C2RustUnnamed_11,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_11 {
    pub bounds: [::core::ffi::c_float; 4],
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_12 {
    pub path_len: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_13 {
    pub size: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_14 {
    pub mtime: uint32_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_15 {
    pub size: uint32_t,
}
pub type ask = ::core::ffi::c_uint;
pub const C_FLSH: ask = 1213418566;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct ask_t {
    pub tag: ask,
    pub c2rust_unnamed: C2RustUnnamed_16,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub union C2RustUnnamed_16 {
    pub term: C2RustUnnamed_19,
    pub fenc: C2RustUnnamed_18,
    pub flsh: C2RustUnnamed_17,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_17 {
    pub fid: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_18 {
    pub fid: ::core::ffi::c_int,
    pub pos: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_19 {
    pub pid: ::core::ffi::c_int,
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
pub struct fileentry_s {
    pub path: *const ::core::ffi::c_char,
    pub fs_stat: stat,
    pub fs_data: *mut tbuf,
    pub pic_cache: pic_cache,
    pub edit_data: *mut tbuf,
    pub promised: bool,
    pub edit_data_from_convergence: bool,
    pub saved: C2RustUnnamed_20,
    pub seen: ::core::ffi::c_int,
    pub debug_rollback_invalidation: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_20 {
    pub data: *mut tbuf,
    pub level: accesslevel,
    pub snap: mark_t,
    pub was_read: bool,
}
pub type fileentry_t = fileentry_s;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct filecell_s {
    pub snap: mark_t,
    pub entry: *mut fileentry_t,
    /// What TeX has read ahead of a file that was written anew since, up to `read_end`.
    pub read: *mut tbuf,
    pub read_end: ::core::ffi::c_int,
    /// Where the last read began, -1 before the first one.
    pub read_pos: ::core::ffi::c_int,
    pub writes: bool,
}
pub type filecell_t = filecell_s;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct state_t {
    pub table: [filecell_t; 1024],
    pub __stdoutp: filecell_t,
    pub document: filecell_t,
    pub synctex: filecell_t,
    pub log: filecell_t,
}
pub type filesystem_t = filesystem_s;
pub type log_t = log_s;
pub type txp_engine_status = ::core::ffi::c_uint;
pub const DOC_TERMINATED: txp_engine_status = 1;
pub const DOC_RUNNING: txp_engine_status = 0;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct tex_engine {
    pub name: *mut ::core::ffi::c_char,
    pub engine_path: *mut ::core::ffi::c_char,
    pub inclusion_path: *mut ::core::ffi::c_char,
    pub fs: *mut filesystem_t,
    pub st: state_t,
    pub log: *mut log_t,
    pub c: *mut channel_t,
    pub processes: [process_t; 32],
    pub process_count: ::core::ffi::c_int,
    pub trace: *mut trace_entry_t,
    pub trace_cap: ::core::ffi::c_int,
    pub fences: [fence_t; 16],
    pub fence_pos: ::core::ffi::c_int,
    pub restart: mark_t,
    pub dvi: *mut xdv_index,
    pub log_entry: *mut fileentry_t,
    pub rollback: C2RustUnnamed_21,
    pub aux_dirty: bool,
    pub finishing: bool,
    pub root_pid: ::core::ffi::c_int,
    pub last_status: ::core::ffi::c_int,
    pub last_query: timespec,
    pub snapshot_barrier: ::core::ffi::c_int,
    pub barrier_pending: bool,
    pub max_pass_tokens: ::core::ffi::c_int,
    pub last_total_tokens: ::core::ffi::c_int,
    pub written_paths: *mut ::core::ffi::c_void,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_21 {
    pub trace_len: ::core::ffi::c_int,
    pub offset: ::core::ffi::c_int,
    pub flush: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct fence_t {
    pub entry: *mut fileentry_t,
    pub position: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct trace_entry_t {
    pub entry: *mut fileentry_t,
    pub seen: ::core::ffi::c_int,
    pub time: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct process_t {
    pub pid: ::core::ffi::c_int,
    pub fd: ::core::ffi::c_int,
    pub trace_len: ::core::ffi::c_int,
    pub fork_time: ::core::ffi::c_int,
    pub snap: mark_t,
    pub forked: bool,
    pub pinned: bool,
}
const SNAPSHOT_TOKEN_INTERVAL: ::core::ffi::c_int = 100_000;
const ADAPTIVE_COLD_DIVISOR: ::core::ffi::c_int = 32;
const ADAPTIVE_KNOWN_DIVISOR: ::core::ffi::c_int = 64;

fn snapshot_token_interval(
    current_tokens: ::core::ffi::c_int,
    last_total_tokens: ::core::ffi::c_int,
) -> ::core::ffi::c_int {
    let dynamic = (current_tokens.max(0) / ADAPTIVE_COLD_DIVISOR).max(SNAPSHOT_TOKEN_INTERVAL);
    let known = (last_total_tokens.max(0) / ADAPTIVE_KNOWN_DIVISOR).max(SNAPSHOT_TOKEN_INTERVAL);
    dynamic.max(known)
}
pub const MAX_PROCESS: C2RustUnnamed_22 = 32;
pub type C2RustUnnamed_22 = ::core::ffi::c_uint;
pub const __DARWIN_NULL: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<::core::ffi::c_void>();
pub const SIGTERM: ::core::ffi::c_int = 15 as ::core::ffi::c_int;
pub const WNOHANG: ::core::ffi::c_int = 0x1 as ::core::ffi::c_int;
pub const NULL: *mut ::core::ffi::c_void = __DARWIN_NULL;
pub const INT_MAX: ::core::ffi::c_int = 2147483647 as ::core::ffi::c_int;
pub const STDOUT_FILENO: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const STDERR_FILENO: ::core::ffi::c_int = 2 as ::core::ffi::c_int;
pub const F_SETFD: ::core::ffi::c_int = 2 as ::core::ffi::c_int;
pub const FD_CLOEXEC: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const S_IFMT: ::core::ffi::c_int = 0o170000 as ::core::ffi::c_int;
pub const S_IFREG: ::core::ffi::c_int = 0o100000 as ::core::ffi::c_int;
pub const EINTR: ::core::ffi::c_int = 4 as ::core::ffi::c_int;
pub const SOCK_STREAM: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const AF_UNIX: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const AF_LOCAL: ::core::ffi::c_int = AF_UNIX;
pub const PF_LOCAL: ::core::ffi::c_int = AF_LOCAL;
pub const PF_UNIX: ::core::ffi::c_int = PF_LOCAL;
pub const true_0: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const false_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
pub const MAX_FILES: ::core::ffi::c_int = 1024 as ::core::ffi::c_int;
unsafe extern "C" fn maxi(
    mut a: ::core::ffi::c_int,
    mut b: ::core::ffi::c_int,
) -> ::core::ffi::c_int {
    return if a > b { a } else { b };
}
unsafe extern "C" fn touch_query_clock(mut self_0: *mut tex_engine) {
    clock_gettime(_CLOCK_MONOTONIC, &raw mut (*self_0).last_query);
}
unsafe extern "C" fn get_process(mut t: *mut tex_engine) -> *mut process_t {
    if (*t).process_count == 0 as ::core::ffi::c_int {
        fprintf(
            __stderrp,
            b"Aborting from driver/engine_tex.c:133\n\0" as *const u8 as *const ::core::ffi::c_char,
        );
        print_backtrace();
        abort();
    }
    return (&raw mut (*t).processes as *mut process_t)
        .offset(((*t).process_count - 1 as ::core::ffi::c_int) as isize)
        as *mut process_t;
}
unsafe extern "C" fn last_index(
    mut path: *mut ::core::ffi::c_char,
    mut needle: ::core::ffi::c_char,
) -> *mut ::core::ffi::c_char {
    let mut result: *mut ::core::ffi::c_char = path;
    while *path != 0 {
        if *path as ::core::ffi::c_int == needle as ::core::ffi::c_int {
            result = path.offset(1 as ::core::ffi::c_int as isize);
        }
        path = path.offset(1 as ::core::ffi::c_int as isize);
    }
    return result;
}
unsafe extern "C" fn exec_xelatex_generic(
    mut args: *mut *mut ::core::ffi::c_char,
    mut fd: *mut ::core::ffi::c_int,
) -> pid_t {
    let mut sockets: [::core::ffi::c_int; 2] = [0; 2];
    if socketpair(
        PF_UNIX,
        SOCK_STREAM,
        0 as ::core::ffi::c_int,
        &raw mut sockets as *mut ::core::ffi::c_int,
    ) != 0 as ::core::ffi::c_int
    {
        perror(b"exec_xelatex socketpair\0" as *const u8 as *const ::core::ffi::c_char);
        return -1;
    }
    let mut buf: [::core::ffi::c_char; 30] = [0; 30];
    snprintf(
        &raw mut buf as *mut ::core::ffi::c_char,
        30 as size_t,
        b"%d\0" as *const u8 as *const ::core::ffi::c_char,
        sockets[1 as ::core::ffi::c_int as usize],
    );
    static mut env_init: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    if env_init == 0 {
        env_init = 1 as ::core::ffi::c_int;
        setenv(
            b"OBJC_DISABLE_INITIALIZE_FORK_SAFETY\0" as *const u8 as *const ::core::ffi::c_char,
            b"YES\0" as *const u8 as *const ::core::ffi::c_char,
            1 as ::core::ffi::c_int,
        );
    }
    let mut pid: pid_t = fork();
    if pid == -(1 as pid_t) {
        perror(b"exec_xelatex fork\0" as *const u8 as *const ::core::ffi::c_char);
        close(sockets[0]);
        close(sockets[1]);
        return -1;
    }
    if pid == 0 as pid_t {
        close(sockets[0 as ::core::ffi::c_int as usize]);
        // Here, not before the fork: other threads read the environment of this process.
        setenv(
            b"TEXPRESSO_FD\0" as *const u8 as *const ::core::ffi::c_char,
            &raw mut buf as *mut ::core::ffi::c_char,
            1 as ::core::ffi::c_int,
        );
        dup2(STDERR_FILENO, STDOUT_FILENO);
        execv(*args.offset(0 as ::core::ffi::c_int as isize), args);
        _exit(2 as ::core::ffi::c_int);
    }
    close(sockets[1 as ::core::ffi::c_int as usize]);
    fcntl(
        sockets[0 as ::core::ffi::c_int as usize],
        F_SETFD,
        FD_CLOEXEC,
    );
    *fd = sockets[0 as ::core::ffi::c_int as usize];
    return pid;
}
/// The main file as the engine's command line takes it: a name that starts with
/// a hyphen would be an option.
unsafe fn file_argument(filename: *const ::core::ffi::c_char) -> std::ffi::CString {
    let name = std::ffi::CStr::from_ptr(filename);
    if *filename == b'-' as ::core::ffi::c_char {
        return std::ffi::CString::new([b"./", name.to_bytes()].concat()).unwrap();
    }
    name.to_owned()
}
unsafe extern "C" fn exec_xelatex(
    mut engine_path: *mut ::core::ffi::c_char,
    mut filename: *const ::core::ffi::c_char,
    mut fd: *mut ::core::ffi::c_int,
) -> pid_t {
    let filename = file_argument(filename);
    let mut args: [*mut ::core::ffi::c_char; 4] = [
        engine_path,
        b"-texpresso\0" as *const u8 as *const ::core::ffi::c_char as *mut ::core::ffi::c_char,
        filename.as_ptr() as *mut ::core::ffi::c_char,
        ::core::ptr::null_mut::<::core::ffi::c_char>(),
    ];
    let mut pid: pid_t = exec_xelatex_generic(&raw mut args as *mut *mut ::core::ffi::c_char, fd);
    if pid == -1 {
        return pid;
    }
    fprintf(
        __stderrp,
        b"[process] launched pid %d (using %s)\n\0" as *const u8 as *const ::core::ffi::c_char,
        pid,
        engine_path,
    );
    return pid;
}
unsafe extern "C" fn reap_root(mut self_0: *mut tex_engine, mut wait: bool) {
    if (*self_0).root_pid <= 0 as ::core::ffi::c_int {
        return;
    }
    let mut status: ::core::ffi::c_int = 0;
    let mut r: pid_t = 0;
    loop {
        r = waitpid(
            (*self_0).root_pid as pid_t,
            &raw mut status,
            if wait as ::core::ffi::c_int != 0 {
                0 as ::core::ffi::c_int
            } else {
                WNOHANG
            },
        );
        if !(r == -(1 as pid_t) && *__error() == EINTR) {
            break;
        }
    }
    if r == (*self_0).root_pid as pid_t {
        (*self_0).last_status = status;
        (*self_0).root_pid = 0 as ::core::ffi::c_int;
    }
}
unsafe extern "C" fn prepare_process(mut self_0: *mut tex_engine) {
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        reap_root(self_0, false_0 != 0);
        log_rollback((*self_0).log, (*self_0).restart);
        (*self_0).process_count = 1 as ::core::ffi::c_int;
        let mut p: *mut process_t = get_process(self_0);
        (*p).pid = exec_xelatex((*self_0).engine_path, (*self_0).name, &raw mut (*p).fd)
            as ::core::ffi::c_int;
        if (*p).pid == -1 {
            // No process to signal: kill(-1) would reach every process of the user.
            (*self_0).process_count = 0;
            return;
        }
        (*p).trace_len = 0 as ::core::ffi::c_int;
        (*p).fork_time = 0 as ::core::ffi::c_int;
        (*p).forked = false_0 != 0;
        (*p).pinned = false_0 != 0;
        (*self_0).max_pass_tokens = 0 as ::core::ffi::c_int;
        (*self_0).root_pid = (*p).pid;
        if !channel_handshake((*self_0).c, (*p).fd) {
            fprintf(
                __stderrp,
                b"[process] handshake failed\n\0" as *const u8
                    as *const ::core::ffi::c_char,
            );
            pop_process(self_0);
            return;
        }
        // The handshake waits out format generation; the watchdog's idle
        // interval starts once the engine is ready to query.
        touch_query_clock(self_0);
    }
}
unsafe extern "C" fn close_process(mut p: *mut process_t) {
    if (*p).fd != -(1 as ::core::ffi::c_int) {
        kill((*p).pid as pid_t, SIGTERM);
        close((*p).fd);
        (*p).fd = -(1 as ::core::ffi::c_int);
    }
}
unsafe extern "C" fn pop_process(mut self_0: *mut tex_engine) {
    let mut p: *mut process_t = get_process(self_0);
    close_process(p);
    channel_reset((*self_0).c);
    (*self_0).process_count -= 1 as ::core::ffi::c_int;
    let mut mark: mark_t = if (*self_0).process_count > 0 as ::core::ffi::c_int {
        (*get_process(self_0)).snap
    } else {
        (*self_0).restart
    };
    log_rollback((*self_0).log, mark);
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        reap_root(self_0, true_0 != 0);
    }
}
unsafe extern "C" fn clear_convergence_stash(mut self_0: *mut tex_engine) {
    let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
    let mut index: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    loop {
        e = filesystem_scan((*self_0).fs, &raw mut index);
        if e.is_null() {
            break;
        }
        if (*e).edit_data_from_convergence as ::core::ffi::c_int != 0 && !(*e).edit_data.is_null() {
            tbuf_drop((*e).edit_data);
            (*e).edit_data = ::core::ptr::null_mut::<tbuf>();
            (*e).edit_data_from_convergence = false_0 != 0;
        }
    }
    (*self_0).aux_dirty = false_0 != 0;
    (*self_0).finishing = false_0 != 0;
}
unsafe extern "C" fn read_query(
    mut self_0: *mut tex_engine,
    mut t: *mut channel_t,
    mut q: *mut query_t,
) -> bool {
    let mut p: *mut process_t = get_process(self_0);
    let mut result: bool = channel_read_query(t, (*p).fd, q);
    if !result {
        fprintf(
            __stderrp,
            b"[process] terminating process\n\0" as *const u8 as *const ::core::ffi::c_char,
        );
        close_process(p);
    }
    return result;
}
fn select_decimation_keeps(processes: &[process_t]) -> [bool; 32] {
    let mut keep: [bool; 32] = [false; 32];
    let count = processes.len().min(MAX_PROCESS as usize);
    if count == 0 {
        return keep;
    }
    keep[0] = true;
    let mut target: ::core::ffi::c_int = 32;
    for (i, p) in processes[..count].iter().enumerate() {
        if p.pinned {
            keep[i] = true;
        }
        if p.trace_len >= target {
            keep[i] = true;
            target = target.saturating_mul(2);
        }
    }
    target = processes[count - 1].trace_len;
    let mut delta: ::core::ffi::c_int = 32;
    for i in (0..count).rev() {
        let trace_len = processes[i].trace_len;
        if trace_len <= target {
            keep[i] = true;
            delta = delta.saturating_mul(2);
            target = target.saturating_sub(delta);
        } else if keep[i] {
            delta = delta.saturating_mul(2);
            target = trace_len.saturating_sub(delta);
        }
    }
    let kept_count = keep[..count].iter().filter(|&&k| k).count();
    if kept_count >= MAX_PROCESS as usize {
        if let Some(drop_idx) = (1..count - 1).rev().find(|&idx| keep[idx] && !processes[idx].pinned) {
            keep[drop_idx] = false;
        } else if count >= 2 {
            keep[count - 2] = false;
        }
    }
    keep
}
unsafe extern "C" fn decimate_processes(mut self_0: *mut tex_engine) {
    let count = ((*self_0).process_count.max(0) as usize).min(MAX_PROCESS as usize);
    let keep = select_decimation_keeps(&(*self_0).processes[..count]);
    let mut i_1: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    let mut j: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while j < (*self_0).process_count {
        if !keep[j as usize] {
            close_process(
                (&raw mut (*self_0).processes as *mut process_t).offset(j as isize)
                    as *mut process_t,
            );
        } else {
            if i_1 != j {
                (*self_0).processes[i_1 as usize] = (*self_0).processes[j as usize];
            }
            i_1 += 1;
        }
        j += 1;
    }
    (*self_0).process_count = i_1;
    fprintf(
        __stderrp,
        b"[process] decimated snapshots to %d\n\0" as *const u8 as *const ::core::ffi::c_char,
        (*self_0).process_count,
    );
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_free(mut self_0: *mut tex_engine) {
    while (*self_0).process_count > 0 as ::core::ffi::c_int {
        pop_process(self_0 as *mut tex_engine);
    }
    reap_root(self_0 as *mut tex_engine, true_0 != 0);
    xdv_index_free((*self_0).dvi);
    filesystem_free((*self_0).fs);
    log_free((*self_0).log);
    channel_free((*self_0).c);
    if !(*self_0).written_paths.is_null() {
        drop(Box::from_raw((*self_0).written_paths as *mut WrittenPathMap));
        (*self_0).written_paths = ::core::ptr::null_mut();
    }
    free((*self_0).trace as *mut ::core::ffi::c_void);
    free((*self_0).name as *mut ::core::ffi::c_void);
    free((*self_0).engine_path as *mut ::core::ffi::c_void);
    free((*self_0).inclusion_path as *mut ::core::ffi::c_void);
    free(self_0 as *mut ::core::ffi::c_void);
}
unsafe extern "C" fn expand_path(
    mut inclusion_path: *mut *const ::core::ffi::c_char,
    mut name: *const ::core::ffi::c_char,
    mut buffer: *mut ::core::ffi::c_char,
) -> *const ::core::ffi::c_char {
    if (*inclusion_path).is_null()
        || *(*inclusion_path).offset(0 as ::core::ffi::c_int as isize) == 0
    {
        return ::core::ptr::null::<::core::ffi::c_char>();
    }
    if *name.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int == '/' as i32 {
        return ::core::ptr::null::<::core::ffi::c_char>();
    }
    if *name.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int == '.' as i32
        && *name.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_int == '/' as i32
    {
        name = name.offset(2 as ::core::ffi::c_int as isize);
        while *name as ::core::ffi::c_int == '/' as i32 {
            name = name.offset(1 as ::core::ffi::c_int as isize);
        }
    }
    let mut p: *mut ::core::ffi::c_char = buffer as *mut ::core::ffi::c_char;
    let mut i: *const ::core::ffi::c_char = *inclusion_path;
    while *i != 0 {
        if p >= buffer.offset(1023 as ::core::ffi::c_int as isize) {
            return ::core::ptr::null::<::core::ffi::c_char>();
        }
        *p = *i;
        p = p.offset(1 as ::core::ffi::c_int as isize);
        i = i.offset(1 as ::core::ffi::c_int as isize);
    }
    *inclusion_path = i.offset(1 as ::core::ffi::c_int as isize);
    if p > buffer
        && *p.offset(-(1 as ::core::ffi::c_int) as isize) as ::core::ffi::c_int != '/' as i32
    {
        if p >= buffer.offset(1023 as ::core::ffi::c_int as isize) {
            return ::core::ptr::null::<::core::ffi::c_char>();
        }
        *p.offset(0 as ::core::ffi::c_int as isize) = '/' as i32 as ::core::ffi::c_char;
        p = p.offset(1 as ::core::ffi::c_int as isize);
    }
    while *name != 0 {
        if p >= buffer.offset(1023 as ::core::ffi::c_int as isize) {
            return ::core::ptr::null::<::core::ffi::c_char>();
        }
        *p = *name;
        p = p.offset(1 as ::core::ffi::c_int as isize);
        name = name.offset(1 as ::core::ffi::c_int as isize);
    }
    *p = '\0' as i32 as ::core::ffi::c_char;
    return buffer as *const ::core::ffi::c_char;
}
/// The running process sent a query that does not fit its state. Stopping it ends
/// the pass like a crash: the driver runs the current text once more from scratch
/// and reports a failure when that run breaks too.
unsafe fn stop_broken_process(self_0: *mut tex_engine, q: *mut query_t) {
    let tag = (*q).tag.to_le_bytes();
    eprintln!("[process] invalid {} query, stopping the engine", String::from_utf8_lossy(&tag));
    close_process(get_process(self_0));
    channel_reset((*self_0).c);
}
fn valid_fid(fid: file_id) -> bool {
    (0..MAX_FILES).contains(&fid)
}
unsafe extern "C" fn record_seen(
    mut self_0: *mut tex_engine,
    mut entry: *mut fileentry_t,
    mut seen: ::core::ffi::c_int,
    mut time: ::core::ffi::c_int,
) {
    let mut p: *mut process_t = get_process(self_0);
    if (*p).trace_len > 0 as ::core::ffi::c_int
        && (*(*self_0)
            .trace
            .offset(((*p).trace_len - 1 as ::core::ffi::c_int) as isize))
        .entry
            == entry
        && ((*self_0).process_count <= 1 as ::core::ffi::c_int
            || (*self_0).processes[((*self_0).process_count - 2 as ::core::ffi::c_int) as usize]
                .trace_len
                != (*p).trace_len)
    {
        (*(*self_0)
            .trace
            .offset(((*p).trace_len - 1 as ::core::ffi::c_int) as isize))
        .time = time;
        (*entry).seen = seen;
        return;
    }
    if (*p).trace_len == (*self_0).trace_cap {
        let mut new_cap: ::core::ffi::c_int = if (*self_0).trace_cap == 0 as ::core::ffi::c_int {
            8 as ::core::ffi::c_int
        } else {
            (*self_0).trace_cap * 2 as ::core::ffi::c_int
        };
        let mut newtr: *mut trace_entry_t = calloc(
            ::core::mem::size_of::<trace_entry_t>() as size_t,
            new_cap as size_t,
        ) as *mut trace_entry_t;
        if newtr.is_null() {
            abort();
        }
        if !(*self_0).trace.is_null() {
            memcpy(
                newtr as *mut ::core::ffi::c_void,
                (*self_0).trace as *const ::core::ffi::c_void,
                ((*self_0).trace_cap as size_t)
                    .wrapping_mul(::core::mem::size_of::<trace_entry_t>() as size_t),
            );
            free((*self_0).trace as *mut ::core::ffi::c_void);
        }
        (*self_0).trace = newtr;
        (*self_0).trace_cap = new_cap;
    }
    *(*self_0).trace.offset((*p).trace_len as isize) = trace_entry_t {
        entry: entry,
        seen: (*entry).seen,
        time: time,
    };
    (*entry).seen = seen;
    (*p).trace_len += 1 as ::core::ffi::c_int;
}
unsafe extern "C" fn entry_data(mut e: *mut fileentry_t) -> *mut tbuf {
    if !(*e).saved.data.is_null() {
        return (*e).saved.data;
    }
    if !(*e).edit_data.is_null() {
        return (*e).edit_data;
    }
    return (*e).fs_data;
}
unsafe extern "C" fn lookup_path(
    mut self_0: *mut tex_engine,
    mut path: *const ::core::ffi::c_char,
    mut buf: *mut ::core::ffi::c_char,
    mut st: *mut stat,
) -> *const ::core::ffi::c_char {
    let mut st1: stat = stat {
        st_dev: 0,
        st_mode: 0,
        st_nlink: 0,
        st_ino: 0,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_atimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_mtimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_ctimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_birthtimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_size: 0,
        st_blocks: 0,
        st_blksize: 0,
        st_flags: 0,
        st_gen: 0,
        st_lspare: 0,
        st_qspare: [0; 2],
    };
    if st.is_null() {
        st = &raw mut st1;
    }
    let mut fs_path: *const ::core::ffi::c_char = path;
    let mut inclusion_path: *const ::core::ffi::c_char = (*self_0).inclusion_path;
    while !(stat(fs_path, st) != -(1 as ::core::ffi::c_int)
        && (*st).st_mode as ::core::ffi::c_int & S_IFMT == S_IFREG)
    {
        fs_path = expand_path(&raw mut inclusion_path, path, buf);
        if fs_path.is_null() {
            break;
        }
    }
    return fs_path;
}
unsafe extern "C" fn need_snapshot(
    mut self_0: *mut tex_engine,
    mut time: ::core::ffi::c_int,
    mut eager: bool,
) -> bool {
    if !eager && (*self_0).fence_pos != -(1 as ::core::ffi::c_int) {
        return 0 as ::core::ffi::c_int != 0;
    }
    let mut process: ::core::ffi::c_int = (*self_0).process_count - 1 as ::core::ffi::c_int;
    if (*self_0).processes[process as usize].trace_len <= (*self_0).snapshot_barrier {
        return 0 as ::core::ffi::c_int != 0;
    }
    let mut last_time: ::core::ffi::c_int = 0;
    if process > 0 as ::core::ffi::c_int {
        if (*self_0).processes[process as usize].trace_len
            == (*self_0).processes[(process - 1 as ::core::ffi::c_int) as usize].trace_len
        {
            return 0 as ::core::ffi::c_int != 0;
        }
        last_time = (*self_0).processes[(process - 1 as ::core::ffi::c_int) as usize].fork_time;
    } else {
        if !eager && !xdv_index_output_started((*self_0).dvi) {
            return 0 as ::core::ffi::c_int != 0;
        }
        last_time = 0 as ::core::ffi::c_int;
    }
    return eager
        || time.saturating_sub(last_time)
            > snapshot_token_interval(time, (*self_0).last_total_tokens);
}
// Offset of the main file's first line-initial \begin{document} within [pos, pos+n), or -1.
// The AUX file is first read there, so a checkpoint at that line lets an
// auxiliary-file rerun replay only the body.
unsafe fn begin_document_line(
    self_0: *mut tex_engine,
    e: *mut fileentry_t,
    data: *mut tbuf,
    pos: ::core::ffi::c_int,
    n: ssize_t,
) -> ssize_t {
    if n <= 0 || pos < 0 || strcmp((*e).path, (*self_0).name) != 0 {
        return -1;
    }
    let all = std::slice::from_raw_parts((*data).data, (*data).len);
    let (pos, end) = (pos as usize, pos as usize + n as usize);
    let mut at = pos;
    while at < end {
        let line = at;
        let indent = all[line..].iter().take_while(|&&c| c == b' ' || c == b'\t').count();
        if (line == 0 || all[line - 1] == b'\n') && all[line + indent..].starts_with(b"\\begin{document}") {
            return line as ssize_t;
        }
        match all[at..end].iter().position(|&c| c == b'\n') {
            Some(newline) => at += newline + 1,
            None => break,
        }
    }
    -1
}
unsafe fn is_external_font_path(
    path: *const ::core::ffi::c_char,
    kind: txp_file_kind,
) -> bool {
    if !matches!(
        kind,
        TXP_KIND_OPEN_TYPE | TXP_KIND_TRUE_TYPE | TXP_KIND_TYPE1
    ) || path.is_null()
        || *path != b'/' as ::core::ffi::c_char
    {
        return false;
    }
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};
    let p = Path::new(OsStr::from_bytes(
        std::ffi::CStr::from_ptr(path).to_bytes(),
    ));
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let Ok(cwd) = std::env::current_dir() else {
        return false;
    };
    !p.starts_with(&cwd) && !std::fs::canonicalize(p).is_ok_and(|c| c.starts_with(&cwd))
}
unsafe fn canonical_c_path(raw: *const ::core::ffi::c_char) -> Option<std::ffi::CString> {
    if raw.is_null() {
        return None;
    }
    let raw_str = std::ffi::CStr::from_ptr(raw).to_string_lossy();
    let canon = crate::embedded_aux::canonical_vfs_key_for_engine(raw_str.as_ref());
    std::ffi::CString::new(canon).ok()
}
type WrittenPathMap = std::collections::HashMap<usize, std::collections::BTreeSet<String>>;
fn normalize_vfs_key(path: &str) -> &str {
    match path.strip_prefix("./") {
        Some(rest) => rest.trim_start_matches('/'),
        None => path,
    }
}
unsafe fn record_written_path(
    self_0: *mut tex_engine,
    e: *mut fileentry_t,
    written: &str,
) {
    if e.is_null() || written.is_empty() {
        return;
    }
    if (*self_0).written_paths.is_null() {
        (*self_0).written_paths =
            Box::into_raw(Box::new(WrittenPathMap::new())) as *mut ::core::ffi::c_void;
    }
    let map = &mut *((*self_0).written_paths as *mut WrittenPathMap);
    map.entry(e as usize).or_default().insert(written.to_string());
}
unsafe fn clear_written_paths(self_0: *mut tex_engine) {
    if !(*self_0).written_paths.is_null() {
        let map = &mut *((*self_0).written_paths as *mut WrittenPathMap);
        map.clear();
    }
}
unsafe fn written_paths_retargeted(
    self_0: *mut tex_engine,
    e: *mut fileentry_t,
) -> bool {
    if (*self_0).written_paths.is_null() || e.is_null() || (*e).path.is_null() {
        return false;
    }
    let map = &mut *((*self_0).written_paths as *mut WrittenPathMap);
    let Some(paths) = map.get_mut(&(e as usize)) else {
        return false;
    };
    let expected = std::ffi::CStr::from_ptr((*e).path).to_string_lossy();
    let expected = normalize_vfs_key(expected.as_ref());
    let mut changed = false;
    paths.retain(|written| {
        let resolved = crate::embedded_aux::canonical_vfs_key_for_engine(written);
        if normalize_vfs_key(&resolved) != expected {
            changed = true;
            false
        } else {
            true
        }
    });
    if paths.is_empty() {
        map.remove(&(e as usize));
    }
    changed
}
/// A file in TEXINPUTS / format path segments ahead of `.` (CWD).
unsafe fn user_tree_file_before_cwd(
    path: *const ::core::ffi::c_char,
    kind: txp_file_kind,
) -> Option<std::ffi::CString> {
    use crate::xetex_common_texlive_provider::texlive_user_file_before_cwd;
    let name = std::ffi::CStr::from_ptr(path);
    let extension = crate::embedded_aux::default_extension_for_kind(kind as u32);
    texlive_user_file_before_cwd(name, extension).or_else(|| {
        let extension = extension?;
        if name.to_bytes().ends_with(extension.as_bytes()) {
            return None;
        }
        let name = [name.to_bytes(), extension.as_bytes()].concat();
        texlive_user_file_before_cwd(&std::ffi::CString::new(name).ok()?, Some(extension))
    })
}
/// A file the project does not have but TEXINPUTS or the user's TEXMF trees do.
unsafe fn user_tree_file(
    path: *const ::core::ffi::c_char,
    kind: txp_file_kind,
) -> Option<std::ffi::CString> {
    use crate::xetex_common_texlive_provider::texlive_user_file;
    let name = std::ffi::CStr::from_ptr(path);
    let extension = crate::embedded_aux::default_extension_for_kind(kind as u32);
    texlive_user_file(name, extension).or_else(|| {
        let extension = extension?;
        if name.to_bytes().ends_with(extension.as_bytes()) {
            return None;
        }
        let name = [name.to_bytes(), extension.as_bytes()].concat();
        texlive_user_file(&std::ffi::CString::new(name).ok()?, Some(extension))
    })
}
/// A file the project has only in another letter case, under the names kpathsea tries.
unsafe fn project_file_in_other_case(
    path: *const ::core::ffi::c_char,
    kind: txp_file_kind,
) -> Option<std::ffi::CString> {
    use crate::xetex_common_texlive_provider::texlive_other_case;
    let name = std::ffi::CStr::from_ptr(path);
    let extended = crate::embedded_aux::default_extension_for_kind(kind as u32)
        .filter(|extension| !name.to_bytes().ends_with(extension.as_bytes()))
        .and_then(|extension| std::ffi::CString::new([name.to_bytes(), extension.as_bytes()].concat()).ok());
    let bare = !name.to_bytes().rsplit(|&c| c == b'/').next().is_some_and(|leaf| leaf.contains(&b'.'));
    let names = if bare { [extended.as_deref(), Some(name)] } else { [Some(name), extended.as_deref()] };
    let found = names.into_iter().flatten().find_map(|name| texlive_other_case(name));
    found
}
/// True when a file that TeX asked for and did not find is there now.
unsafe fn missing_file_appeared(self_0: *mut tex_engine, e: *mut fileentry_t) -> bool {
    if (*e).seen == INT_MAX && (*e).saved.level == FILE_READ && !(*e).fs_data.is_null() {
        // It came between two places of one run: TeX missed it at the first and read it at the second.
        return (*e).edit_data.is_null();
    }
    if (*e).seen != INT_MAX || (*e).fs_stat.st_ino != 0 || !entry_data(e).is_null() {
        return false;
    }
    let mut buffer: [::core::ffi::c_char; 1024] = [0; 1024];
    let path = lookup_path(
        self_0,
        (*e).path,
        &raw mut buffer as *mut ::core::ffi::c_char,
        ::core::ptr::null_mut::<stat>(),
    );
    use std::os::unix::ffi::OsStrExt;
    if path.is_null() {
        let name = std::ffi::CStr::from_ptr((*e).path);
        crate::xetex_common_texlive_provider::texlive_other_case(name).is_some()
            || *(*e).path != b'/' as ::core::ffi::c_char
                && crate::xetex_common_texlive_provider::texlive_user_file(name, None).is_some()
    } else {
        std::fs::File::open(std::ffi::OsStr::from_bytes(std::ffi::CStr::from_ptr(path).to_bytes())).is_ok()
    }
}
/// Fences only choose where checkpoints go, so one that the engine is already past
/// is dropped.
unsafe fn drop_passed_fences(
    self_0: *mut tex_engine,
    e: *mut fileentry_t,
    pos: ::core::ffi::c_int,
) {
    while (*self_0).fence_pos >= 0
        && (*self_0).fences[(*self_0).fence_pos as usize].entry == e
        && (*self_0).fences[(*self_0).fence_pos as usize].position < pos
    {
        (*self_0).fence_pos -= 1;
    }
}
/// The C library reads and writes the files of TeX in such blocks.
const STDIO_BLOCK: ::core::ffi::c_int = 4096;
/// The text that an open file has at `pos`, and its length. As on a disk, a text that
/// replaced the one TeX was reading shows only behind the block TeX already has, and
/// a file that is still open for writing shows only the blocks that are full.
unsafe fn text_at(
    self_0: *mut tex_engine,
    cell: *mut filecell_t,
    pos: ::core::ffi::c_int,
) -> (*mut tbuf, ::core::ffi::c_int) {
    if pos < (*cell).read_end {
        return ((*cell).read, (*cell).read_end);
    }
    let e = (*cell).entry;
    if e.is_null() || ((*e).saved.level as ::core::ffi::c_uint) < FILE_READ as ::core::ffi::c_uint {
        return (::core::ptr::null_mut(), 0);
    }
    let data = entry_data(e);
    if data.is_null() {
        return (data, 0);
    }
    let mut len = (*data).len as ::core::ffi::c_int;
    let table = &*(&raw const (*self_0).st.table);
    if len > 0 && table.iter().any(|other| other.writes && other.entry == e) {
        len = (len - 1) / STDIO_BLOCK * STDIO_BLOCK;
    }
    (data, len)
}
/// `e` is about to be written anew: its open inputs keep the block they have read.
unsafe fn keep_read_blocks(self_0: *mut tex_engine, e: *mut fileentry_t, time: ::core::ffi::c_int) {
    for fid in 0..MAX_FILES as usize {
        let cell = (&raw mut (*self_0).st.table as *mut filecell_t).add(fid);
        if (*cell).entry != e || (*cell).writes || (*cell).read_pos < (*cell).read_end {
            continue;
        }
        let (data, len) = text_at(self_0, cell, (*cell).read_pos);
        log_filecell((*self_0).log, cell);
        tbuf_keep(data);
        tbuf_drop((*cell).read);
        (*cell).read = data;
        (*cell).read_end = len.min(((*cell).read_pos / STDIO_BLOCK + 1) * STDIO_BLOCK);
        // An edit of this block must lead back to a point before the text was kept.
        if (*e).seen < (*cell).read_end {
            record_seen(self_0, e, (*cell).read_end, time);
        }
    }
}
unsafe extern "C" fn answer_query(mut self_0: *mut tex_engine, mut q: *mut query_t) {
    if (*q).time > (*self_0).max_pass_tokens {
        (*self_0).max_pass_tokens = (*q).time;
    }
    let mut p: *mut process_t = get_process(self_0);
    let mut a: answer_t = answer_t {
        tag: 0 as answer,
        c2rust_unnamed: C2RustUnnamed_10 {
            size: C2RustUnnamed_15 { size: 0 },
        },
    };
    let mut current_block_280: u64;
    match (*q).tag as ::core::ffi::c_uint {
        1146245199 | 1381453903 => {
            if !valid_fid((*q).c2rust_unnamed.open.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut cell: *mut filecell_t = (&raw mut (*self_0).st.table as *mut filecell_t)
                .offset((*q).c2rust_unnamed.open.fid as isize)
                as *mut filecell_t;
            if !(*cell).entry.is_null() {
                return stop_broken_process(self_0, q);
            }
            let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
            let mut fs_path_buffer: [::core::ffi::c_char; 1024] = [0; 1024];
            let mut fs_path: *const ::core::ffi::c_char =
                ::core::ptr::null::<::core::ffi::c_char>();
            let mut open_path_owned: Option<std::ffi::CString> = None;
            let mut open_path: *const ::core::ffi::c_char = (*q).c2rust_unnamed.open.path;
            let mut raw_open_path: Option<String> = None;
            let mut raw_ext_path: Option<String> = None;
            if (*q).tag as ::core::ffi::c_uint
                == Q_OPRD as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                let external_font = is_external_font_path(
                    (*q).c2rust_unnamed.open.path,
                    (*q).c2rust_unnamed.open.kind,
                );
                if !external_font {
                    if !(*q).c2rust_unnamed.open.path.is_null() {
                        raw_open_path = Some(
                            std::ffi::CStr::from_ptr((*q).c2rust_unnamed.open.path)
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                    open_path_owned = canonical_c_path((*q).c2rust_unnamed.open.path);
                    if let Some(ref c) = open_path_owned {
                        open_path = c.as_ptr();
                    }
                }
                e = filesystem_lookup((*self_0).fs, open_path);
                let mut found_before_cwd = false;
                if !external_font
                    && strcmp(open_path, (*self_0).name) != 0 as ::core::ffi::c_int
                    && (e.is_null()
                        || ((*e).saved.data.is_null() && !(*e).edit_data_from_convergence))
                {
                    if let Some(found) = user_tree_file_before_cwd(
                        (*q).c2rust_unnamed.open.path,
                        (*q).c2rust_unnamed.open.kind,
                    ) {
                        raw_open_path = Some(found.to_string_lossy().into_owned());
                        open_path_owned = canonical_c_path(found.as_ptr()).or(Some(found));
                        open_path = open_path_owned.as_ref().unwrap().as_ptr();
                        e = filesystem_lookup((*self_0).fs, open_path);
                        fs_path = open_path;
                        found_before_cwd = true;
                    }
                }
                if found_before_cwd {
                    current_block_280 = 8831408221741692167;
                } else if e.is_null() || entry_data(e).is_null() {
                    fs_path = if external_font {
                        ::core::ptr::null::<::core::ffi::c_char>()
                    } else {
                        lookup_path(
                            self_0,
                            open_path,
                            &raw mut fs_path_buffer as *mut ::core::ffi::c_char,
                            ::core::ptr::null_mut::<stat>(),
                        )
                    };
                    if fs_path.is_null() && !(!e.is_null() && !(*e).edit_data.is_null()) {
                        let mut ext_owned: Option<std::ffi::CString> = None;
                        if !external_font {
                            if let Some(ext) = crate::embedded_aux::default_extension_for_kind(
                                (*q).c2rust_unnamed.open.kind as u32,
                            ) {
                                let raw_str =
                                    std::ffi::CStr::from_ptr((*q).c2rust_unnamed.open.path)
                                        .to_string_lossy();
                                if !raw_str.ends_with(ext) {
                                    let with_ext = format!("{raw_str}{ext}");
                                    let canon_ext =
                                        crate::embedded_aux::canonical_vfs_key_for_engine(
                                            &with_ext,
                                        );
                                    if let Ok(ext_c) = std::ffi::CString::new(canon_ext) {
                                        let e_ext =
                                            filesystem_lookup((*self_0).fs, ext_c.as_ptr());
                                        let fs_ext = if !e_ext.is_null()
                                            && !entry_data(e_ext).is_null()
                                        {
                                            ::core::ptr::null::<::core::ffi::c_char>()
                                        } else {
                                            lookup_path(
                                                self_0,
                                                ext_c.as_ptr(),
                                                &raw mut fs_path_buffer as *mut ::core::ffi::c_char,
                                                ::core::ptr::null_mut::<stat>(),
                                            )
                                        };
                                        if !fs_ext.is_null()
                                            || (!e_ext.is_null() && !(*e_ext).edit_data.is_null())
                                            || (!e_ext.is_null() && !entry_data(e_ext).is_null())
                                        {
                                            let fs_was_ext_ptr = fs_ext == ext_c.as_ptr();
                                            raw_open_path = Some(with_ext);
                                            open_path_owned = Some(ext_c);
                                            open_path =
                                                open_path_owned.as_ref().unwrap().as_ptr();
                                            e = e_ext;
                                            fs_path = if fs_was_ext_ptr {
                                                open_path
                                            } else {
                                                fs_ext
                                            };
                                        } else {
                                            raw_ext_path = Some(with_ext);
                                            ext_owned = Some(ext_c);
                                        }
                                    }
                                }
                            }
                        }
                        if !external_font && fs_path.is_null() && (e.is_null() || entry_data(e).is_null()) {
                            // Read through the driver, a file in TEXINPUTS or ~/texmf is
                            // watched like a project file.
                            if let Some(found) = project_file_in_other_case(
                                (*q).c2rust_unnamed.open.path,
                                (*q).c2rust_unnamed.open.kind,
                            )
                            .or_else(|| {
                                user_tree_file(
                                    (*q).c2rust_unnamed.open.path,
                                    (*q).c2rust_unnamed.open.kind,
                                )
                            }) {
                                raw_open_path = Some(found.to_string_lossy().into_owned());
                                open_path_owned = canonical_c_path(found.as_ptr()).or(Some(found));
                                open_path = open_path_owned.as_ref().unwrap().as_ptr();
                                e = filesystem_lookup((*self_0).fs, open_path);
                                fs_path = open_path;
                            }
                        }
                        if fs_path.is_null() && (e.is_null() || entry_data(e).is_null()) {
                            e = filesystem_lookup_or_create((*self_0).fs, open_path);
                            log_fileentry((*self_0).log, e);
                            (*e).saved.was_read = true;
                            record_seen(self_0, e, INT_MAX, (*q).time);
                            if external_font {
                                // The engine opens it itself: not a missing file for scan_entry.
                                stat(open_path, &raw mut (*e).fs_stat);
                            } else if let Some(ref raw) = raw_open_path {
                                let e_path = std::ffi::CStr::from_ptr((*e).path).to_string_lossy();
                                if normalize_vfs_key(raw) != normalize_vfs_key(e_path.as_ref()) {
                                    record_written_path(self_0, e, raw);
                                }
                            }
                            if let Some(ref ext_c) = ext_owned {
                                let e_ext =
                                    filesystem_lookup_or_create((*self_0).fs, ext_c.as_ptr());
                                log_fileentry((*self_0).log, e_ext);
                                (*e_ext).saved.was_read = true;
                                record_seen(self_0, e_ext, INT_MAX, (*q).time);
                                if let Some(ref raw_ext) = raw_ext_path {
                                    let e_ext_path =
                                        std::ffi::CStr::from_ptr((*e_ext).path).to_string_lossy();
                                    if normalize_vfs_key(raw_ext)
                                        != normalize_vfs_key(e_ext_path.as_ref())
                                    {
                                        record_written_path(self_0, e_ext, raw_ext);
                                    }
                                }
                            }
                            a.tag = A_PASS;
                            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
                            current_block_280 = 9675306770437543583;
                        } else {
                            current_block_280 = 8831408221741692167;
                        }
                    } else {
                        current_block_280 = 8831408221741692167;
                    }
                } else {
                    current_block_280 = 8831408221741692167;
                }
            } else {
                current_block_280 = 8831408221741692167;
            }
            match current_block_280 {
                9675306770437543583 => {}
                _ => {
                    if e.is_null() {
                        e = filesystem_lookup_or_create((*self_0).fs, open_path);
                    }
                    if let Some(ref raw) = raw_open_path {
                        record_written_path(self_0, e, raw);
                    }
                    log_filecell((*self_0).log, cell);
                    log_fileentry((*self_0).log, e);
                    (*cell).entry = e;
                    (*cell).read_pos = -1;
                    if (*e).seen < 0 as ::core::ffi::c_int {
                        record_seen(self_0, e, 0 as ::core::ffi::c_int, (*q).time);
                    }
                    let mut level: accesslevel = (if (*q).tag as ::core::ffi::c_uint
                        == Q_OPRD as ::core::ffi::c_int as ::core::ffi::c_uint
                    {
                        FILE_READ as ::core::ffi::c_int
                    } else {
                        FILE_WRITE as ::core::ffi::c_int
                    }) as accesslevel;
                    if level as ::core::ffi::c_uint
                        == FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                    {
                        (*e).saved.was_read = true;
                        if ((*e).saved.level as ::core::ffi::c_uint)
                            < FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                        {
                            if fs_path.is_null() {
                                fs_path = lookup_path(
                                    self_0,
                                    open_path,
                                    &raw mut fs_path_buffer as *mut ::core::ffi::c_char,
                                    ::core::ptr::null_mut::<stat>(),
                                );
                            }
                            if fs_path.is_null() && !(*e).edit_data.is_null() {
                                (*e).saved.level = FILE_READ;
                                memset(
                                    &raw mut (*e).fs_stat as *mut ::core::ffi::c_void,
                                    0 as ::core::ffi::c_int,
                                    ::core::mem::size_of::<stat>() as size_t,
                                );
                                current_block_280 = 15004371738079956865;
                            } else {
                                if fs_path == open_path {
                                    fs_path = (*e).path;
                                }
                                // Null: deleted since the last scan, which had read it.
                                let mut data: *mut tbuf = if fs_path.is_null() { ::core::ptr::null_mut() } else { tbuf_read_file(fs_path) };
                                if data.is_null() {
                                    // As scan_entry leaves a missing file, to see when it is back.
                                    tbuf_drop((*e).fs_data);
                                    (*e).fs_data = ::core::ptr::null_mut::<tbuf>();
                                    (*e).fs_stat.st_ino = 0;
                                    log_filecell((*self_0).log, cell);
                                    (*cell).entry = ::core::ptr::null_mut::<fileentry_t>();
                                    record_seen(self_0, e, INT_MAX, (*q).time);
                                    a.tag = A_PASS;
                                    channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
                                    current_block_280 = 9675306770437543583;
                                } else {
                                    tbuf_drop((*e).fs_data);
                                    (*e).fs_data = data;
                                    (*e).saved.level = FILE_READ;
                                    let mut measured = (*e).fs_stat;
                                    stat(fs_path, &raw mut (*e).fs_stat);
                                    // scan_entry does not look at a file that TeX has not opened again yet.
                                    if !stat_same(&raw mut measured, &raw mut (*e).fs_stat) {
                                        (*e).pic_cache.type_0 = -(1 as ::core::ffi::c_int);
                                    }
                                    current_block_280 = 15004371738079956865;
                                }
                            }
                        } else {
                            current_block_280 = 15004371738079956865;
                        }
                    } else {
                        keep_read_blocks(self_0, e, (*q).time);
                        (*cell).writes = true_0 != 0;
                        tbuf_drop((*e).saved.data);
                        (*e).saved.data = tbuf_new(1024 as size_t);
                        (*e).saved.level = level;
                        current_block_280 = 15004371738079956865;
                    }
                    match current_block_280 {
                        9675306770437543583 => {}
                        _ => {
                            if level as ::core::ffi::c_uint
                                != FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                            {
                                if strcmp(
                                    (*q).c2rust_unnamed.open.path,
                                    b"stdout\0" as *const u8 as *const ::core::ffi::c_char,
                                ) == 0 as ::core::ffi::c_int
                                {
                                    if !(*self_0).st.__stdoutp.entry.is_null() {
                                        return stop_broken_process(self_0, q);
                                    }
                                    log_filecell((*self_0).log, &raw mut (*self_0).st.__stdoutp);
                                    (*self_0).st.__stdoutp.entry = e;
                                } else {
                                    let mut ext: *mut ::core::ffi::c_char = last_index(
                                        (*q).c2rust_unnamed.open.path,
                                        '.' as i32 as ::core::ffi::c_char,
                                    );
                                    if !ext.is_null() {
                                        if strcmp(
                                            ext,
                                            b"xdv\0" as *const u8 as *const ::core::ffi::c_char,
                                        ) == 0 as ::core::ffi::c_int
                                            || strcmp(
                                                ext,
                                                b"dvi\0" as *const u8 as *const ::core::ffi::c_char,
                                            ) == 0 as ::core::ffi::c_int
                                            || strcmp(
                                                ext,
                                                b"pdf\0" as *const u8 as *const ::core::ffi::c_char,
                                            ) == 0 as ::core::ffi::c_int
                                        {
                                            if pitex_preview_engine::claims_primary_slot(
                                                ::std::ffi::CStr::from_ptr(ext).to_bytes(),
                                                (*self_0).st.document.entry.is_null(),
                                            ) {
                                            log_filecell(
                                                (*self_0).log,
                                                &raw mut (*self_0).st.document,
                                            );
                                            (*self_0).st.document.entry = e;
                                            xdv_index_reset((*self_0).dvi);
                                            }
                                        } else if strcmp(
                                            ext,
                                            b"synctex\0" as *const u8 as *const ::core::ffi::c_char,
                                        ) == 0 as ::core::ffi::c_int
                                        {
                                            if pitex_preview_engine::claims_primary_slot(
                                                ::std::ffi::CStr::from_ptr(ext).to_bytes(),
                                                (*self_0).st.synctex.entry.is_null(),
                                            ) {
                                            log_filecell(
                                                (*self_0).log,
                                                &raw mut (*self_0).st.synctex,
                                            );
                                            (*self_0).st.synctex.entry = e;
                                            }
                                        } else if strcmp(
                                            ext,
                                            b"log\0" as *const u8 as *const ::core::ffi::c_char,
                                        ) == 0 as ::core::ffi::c_int
                                        {
                                            if pitex_preview_engine::claims_primary_slot(
                                                ::std::ffi::CStr::from_ptr(ext).to_bytes(),
                                                (*self_0).st.log.entry.is_null(),
                                            ) {
                                            log_filecell((*self_0).log, &raw mut (*self_0).st.log);
                                            (*self_0).st.log.entry = e;
                                            (*self_0).log_entry = e;
                                            }
                                        }
                                    }
                                }
                            }
                            let reply_path: *const ::core::ffi::c_char =
                                if level as ::core::ffi::c_uint
                                    == FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                                {
                                    (*e).path
                                } else {
                                    (*q).c2rust_unnamed.open.path
                                };
                            let mut n: ::core::ffi::c_int =
                                strlen(reply_path) as ::core::ffi::c_int;
                            a.c2rust_unnamed.open.path_len = n;
                            a.tag = A_OPEN;
                            memmove(
                                channel_get_buffer((*self_0).c, n as size_t),
                                reply_path as *const ::core::ffi::c_void,
                                n as size_t,
                            );
                            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
                        }
                    }
                }
            }
        }
        1145128274 => {
            if !valid_fid((*q).c2rust_unnamed.read.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut cell_1: *mut filecell_t = (&raw mut (*self_0).st.table
                as *mut filecell_t)
                .offset((*q).c2rust_unnamed.read.fid as isize) as *mut filecell_t;
            let mut e_0: *mut fileentry_t = (*cell_1).entry;
            let (data_0, len_0) = text_at(self_0, cell_1, (*q).c2rust_unnamed.read.pos);
            if data_0.is_null()
                || (*q).c2rust_unnamed.read.size < 0
                || (*q).c2rust_unnamed.read.pos < 0
                || (*q).c2rust_unnamed.read.pos > len_0 && (*cell_1).read.is_null()
            {
                return stop_broken_process(self_0, q);
            }
            if !(*e_0).saved.was_read {
                log_fileentry((*self_0).log, e_0);
                (*e_0).saved.was_read = true;
            }
            let mut n_0: ssize_t = (*q).c2rust_unnamed.read.size as ssize_t;
            // A text written over the one TeX was reading can end before this place.
            n_0 = n_0.min((len_0 as ssize_t - (*q).c2rust_unnamed.read.pos as ssize_t).max(0));
            let avail_n: ssize_t = n_0;
            drop_passed_fences(self_0, e_0, (*q).c2rust_unnamed.read.pos);
            let mut fork_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
            if (*self_0).fence_pos >= 0 as ::core::ffi::c_int
                && (*self_0).fences[(*self_0).fence_pos as usize].entry == e_0
                && ((*self_0).fences[(*self_0).fence_pos as usize].position as ssize_t)
                    < (*q).c2rust_unnamed.read.pos as ssize_t + n_0
            {
                n_0 = ((*self_0).fences[(*self_0).fence_pos as usize].position
                    - (*q).c2rust_unnamed.read.pos) as ssize_t;
                fork_0 = (n_0 == 0 as ssize_t) as ::core::ffi::c_int;
            }
            let begin_document = begin_document_line(
                self_0,
                e_0,
                data_0,
                (*q).c2rust_unnamed.read.pos,
                if fork_0 != 0 { avail_n } else { n_0 },
            );
            if fork_0 == 0 && begin_document > (*q).c2rust_unnamed.read.pos as ssize_t {
                // End this chunk at that line so the next read can fork there.
                n_0 = begin_document - (*q).c2rust_unnamed.read.pos as ssize_t;
            }
            let is_begin_document = begin_document == (*q).c2rust_unnamed.read.pos as ssize_t;
            if fork_0 != 0 {
                (*p).pinned = is_begin_document;
                (*p).fork_time = (*q).time;
                a.tag = A_FORK;
                (*self_0).fence_pos -= 1 as ::core::ffi::c_int;
            } else if need_snapshot(
                self_0,
                (*q).time,
                is_begin_document,
            ) {
                (*p).pinned = is_begin_document;
                (*p).fork_time = (*q).time;
                a.tag = A_FORK;
            } else {
                (*p).pinned = false;
                memmove(
                    channel_get_buffer((*self_0).c, n_0 as size_t),
                    (*data_0).data.offset((*q).c2rust_unnamed.read.pos as isize)
                        as *const ::core::ffi::c_void,
                    n_0 as size_t,
                );
                log_filecell((*self_0).log, cell_1);
                (*cell_1).read_pos = (*q).c2rust_unnamed.read.pos;
                a.tag = A_READ;
                a.c2rust_unnamed.read.size = n_0 as ::core::ffi::c_int;
            }
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1145983041 => {
            let mut e_1: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
            if (*q).c2rust_unnamed.apnd.fid == -(1 as ::core::ffi::c_int) {
                e_1 = (*self_0).st.__stdoutp.entry;
                if e_1.is_null() {
                    e_1 = filesystem_lookup_or_create(
                        (*self_0).fs,
                        b"stdout\0" as *const u8 as *const ::core::ffi::c_char,
                    );
                    log_fileentry((*self_0).log, e_1);
                    log_filecell((*self_0).log, &raw mut (*self_0).st.__stdoutp);
                    (*self_0).st.__stdoutp.entry = e_1;
                    if (*e_1).saved.data.is_null() {
                        (*e_1).saved.data = tbuf_new(1024 as size_t);
                        (*e_1).saved.level = FILE_WRITE;
                    }
                }
            } else {
                if !valid_fid((*q).c2rust_unnamed.apnd.fid) {
                    return stop_broken_process(self_0, q);
                }
                e_1 = (*self_0).st.table[(*q).c2rust_unnamed.apnd.fid as usize].entry;
            }
            if e_1.is_null()
                || (*e_1).saved.level as ::core::ffi::c_uint
                    != FILE_WRITE as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                return stop_broken_process(self_0, q);
            }
            log_fileentry((*self_0).log, e_1);
            tbuf_append(
                (*e_1).saved.data,
                (*q).c2rust_unnamed.apnd.buf as *const ::core::ffi::c_void,
                (*q).c2rust_unnamed.apnd.size as size_t,
            );
            if (*self_0).st.document.entry == e_1 {
                xdv_index_update(
                    (*self_0).dvi,
                    (*(*e_1).saved.data).data,
                    (*(*e_1).saved.data).len,
                );
            } else if !((*self_0).st.synctex.entry == e_1
                || (*self_0).st.log.entry == e_1
                || (*self_0).st.__stdoutp.entry == e_1)
            {
                (*self_0).aux_dirty = true_0 != 0;
            }
            a.tag = A_DONE;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1397705795 => {
            if !valid_fid((*q).c2rust_unnamed.clos.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut cell_0: *mut filecell_t = (&raw mut (*self_0).st.table as *mut filecell_t)
                .offset((*q).c2rust_unnamed.clos.fid as isize)
                as *mut filecell_t;
            let mut e_2: *mut fileentry_t = (*cell_0).entry;
            if e_2.is_null() {
                return stop_broken_process(self_0, q);
            }
            log_filecell((*self_0).log, cell_0);
            (*cell_0).entry = ::core::ptr::null_mut::<fileentry_t>();
            tbuf_drop((*cell_0).read);
            (*cell_0).read = ::core::ptr::null_mut::<tbuf>();
            (*cell_0).read_end = 0;
            (*cell_0).writes = false;
            if (*self_0).st.__stdoutp.entry == e_2 {
                log_filecell((*self_0).log, &raw mut (*self_0).st.__stdoutp);
                (*self_0).st.__stdoutp.entry = ::core::ptr::null_mut::<fileentry_t>();
            }
            if (*self_0).st.log.entry == e_2 {
                log_filecell((*self_0).log, &raw mut (*self_0).st.log);
                (*self_0).st.log.entry = ::core::ptr::null_mut::<fileentry_t>();
            }
            a.tag = A_DONE;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1163544915 => {
            if !valid_fid((*q).c2rust_unnamed.clos.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut cell_2: *mut filecell_t = (&raw mut (*self_0).st.table
                as *mut filecell_t)
                .offset((*q).c2rust_unnamed.clos.fid as isize) as *mut filecell_t;
            let (data_1, len_1) = text_at(self_0, cell_2, INT_MAX);
            if data_1.is_null() {
                return stop_broken_process(self_0, q);
            }
            let e_3: *mut fileentry_t = (*cell_2).entry;
            if !(*e_3).saved.was_read {
                log_fileentry((*self_0).log, e_3);
                (*e_3).saved.was_read = true;
            }
            // Any change of the file can change its size, so TeX has seen it all.
            if len_1 > (*e_3).seen {
                log_fileentry((*self_0).log, e_3);
                record_seen(self_0, e_3, len_1, (*q).time);
            }
            a.tag = A_SIZE;
            a.c2rust_unnamed.size.size = len_1 as uint32_t;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1296651341 => {
            if !valid_fid((*q).c2rust_unnamed.clos.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut e_4: *mut fileentry_t =
                (*self_0).st.table[(*q).c2rust_unnamed.clos.fid as usize].entry;
            if e_4.is_null()
                || ((*e_4).saved.level as ::core::ffi::c_uint)
                    < FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                return stop_broken_process(self_0, q);
            }
            if !(*e_4).saved.was_read {
                log_fileentry((*self_0).log, e_4);
                (*e_4).saved.was_read = true;
            }
            a.tag = A_MTIM;
            a.c2rust_unnamed.mtim.mtime = (*e_4).fs_stat.st_mtimespec.tv_sec as uint32_t;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1313162579 => {
            if !valid_fid((*q).c2rust_unnamed.seen.fid) {
                return stop_broken_process(self_0, q);
            }
            let mut e_5: *mut fileentry_t =
                (*self_0).st.table[(*q).c2rust_unnamed.seen.fid as usize].entry;
            if e_5.is_null() {
                return stop_broken_process(self_0, q);
            }
            if ((*e_5).saved.level as ::core::ffi::c_uint)
                < FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                return stop_broken_process(self_0, q);
            }
            drop_passed_fences(self_0, e_5, (*q).c2rust_unnamed.seen.pos);
            if (*q).c2rust_unnamed.seen.pos > (*e_5).seen {
                log_fileentry((*self_0).log, e_5);
                record_seen(self_0, e_5, (*q).c2rust_unnamed.seen.pos, (*q).time);
            }
        }
        1128878151 => {
            let gpic_canon = canonical_c_path((*q).c2rust_unnamed.gpic.path);
            let gpic_path = gpic_canon
                .as_ref()
                .map(|c| c.as_ptr())
                .unwrap_or((*q).c2rust_unnamed.gpic.path);
            let mut e_6: *mut fileentry_t = filesystem_lookup((*self_0).fs, gpic_path);
            if !e_6.is_null()
                && (*e_6).saved.level as ::core::ffi::c_uint
                    == FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                && !(*q).c2rust_unnamed.gpic.path.is_null()
            {
                let raw = std::ffi::CStr::from_ptr((*q).c2rust_unnamed.gpic.path).to_string_lossy();
                record_written_path(self_0, e_6, raw.as_ref());
            }
            if !e_6.is_null()
                && (*e_6).saved.level as ::core::ffi::c_uint
                    == FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
                && (*e_6).pic_cache.type_0 == (*q).c2rust_unnamed.gpic.type_0
                && (*e_6).pic_cache.page == (*q).c2rust_unnamed.gpic.page
            {
                a.c2rust_unnamed.gpic.bounds[0 as ::core::ffi::c_int as usize] =
                    (*e_6).pic_cache.bounds[0 as ::core::ffi::c_int as usize];
                a.c2rust_unnamed.gpic.bounds[1 as ::core::ffi::c_int as usize] =
                    (*e_6).pic_cache.bounds[1 as ::core::ffi::c_int as usize];
                a.c2rust_unnamed.gpic.bounds[2 as ::core::ffi::c_int as usize] =
                    (*e_6).pic_cache.bounds[2 as ::core::ffi::c_int as usize];
                a.c2rust_unnamed.gpic.bounds[3 as ::core::ffi::c_int as usize] =
                    (*e_6).pic_cache.bounds[3 as ::core::ffi::c_int as usize];
                a.tag = A_GPIC;
            } else {
                a.tag = A_PASS;
            }
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1128878163 => {
            let spic_canon = canonical_c_path((*q).c2rust_unnamed.spic.path);
            let spic_path = spic_canon
                .as_ref()
                .map(|c| c.as_ptr())
                .unwrap_or((*q).c2rust_unnamed.spic.path);
            let mut e_7: *mut fileentry_t = filesystem_lookup((*self_0).fs, spic_path);
            if !e_7.is_null()
                && (*e_7).saved.level as ::core::ffi::c_uint
                    == FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
            {
                if !(*q).c2rust_unnamed.spic.path.is_null() {
                    let raw =
                        std::ffi::CStr::from_ptr((*q).c2rust_unnamed.spic.path).to_string_lossy();
                    record_written_path(self_0, e_7, raw.as_ref());
                }
                (*e_7).pic_cache = (*q).c2rust_unnamed.spic.cache;
            }
            a.tag = A_DONE;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1145849923 => {
            if (*self_0).process_count == MAX_PROCESS as ::core::ffi::c_int {
                decimate_processes(self_0);
                p = get_process(self_0);
            }
            channel_reset((*self_0).c);
            (*self_0).process_count += 1 as ::core::ffi::c_int;
            let mut p2: *mut process_t = get_process(self_0);
            (*p).snap = log_snapshot((*self_0).log);
            (*p2).fd = (*q).c2rust_unnamed.chld.fd;
            (*p2).pid = (*q).c2rust_unnamed.chld.pid;
            (*p2).trace_len = (*p).trace_len;
            (*p2).fork_time = (*p).fork_time;
            (*p2).forked = true_0 != 0;
            (*p2).pinned = false_0 != 0;
            fcntl((*p2).fd, F_SETFD, FD_CLOEXEC);
            a.tag = A_DONE;
            channel_write_answer((*self_0).c, (*p).fd, &raw mut a);
        }
        1112821318 => {
            (*self_0).snapshot_barrier = maxi((*self_0).snapshot_barrier, (*p).trace_len);
            (*self_0).barrier_pending = true_0 != 0;
            fprintf(
                __stderrp,
                b"[process] font barrier at trace position %d\n\0" as *const u8
                    as *const ::core::ffi::c_char,
                (*p).trace_len,
            );
        }
        _ => {}
    };
}
unsafe extern "C" fn revert_trace(mut te: *mut trace_entry_t) {
    (*(*te).entry).seen = (*te).seen;
}
unsafe extern "C" fn rollback_processes(
    mut self_0: *mut tex_engine,
    mut reverted: ::core::ffi::c_int,
    mut trace: ::core::ffi::c_int,
) {
    // A checkpoint wakes up: the time the document lay idle is not a stall of this pass.
    touch_query_clock(self_0);
    (*self_0).aux_dirty = false_0 != 0;
    (*self_0).finishing = false_0 != 0;
    while (*self_0).process_count > 0 as ::core::ffi::c_int
        && ((*get_process(self_0)).trace_len > trace
            || (*get_process(self_0)).fd == -(1 as ::core::ffi::c_int))
    {
        pop_process(self_0);
    }
    let mut trace_len: ::core::ffi::c_int = if (*self_0).process_count == 0 as ::core::ffi::c_int {
        0 as ::core::ffi::c_int
    } else {
        (*get_process(self_0)).trace_len
    };
    while reverted > trace_len {
        reverted -= 1;
        revert_trace((*self_0).trace.offset(reverted as isize) as *mut trace_entry_t);
    }
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        reset_seen_for_respawn(self_0);
        (*self_0).fence_pos = -(1 as ::core::ffi::c_int);
    } else {
        let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
        let mut index: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
        loop {
            e = filesystem_scan((*self_0).fs, &raw mut index);
            if e.is_null() {
                break;
            }
            if (*e).saved.level as ::core::ffi::c_uint
                == FILE_NONE as ::core::ffi::c_int as ::core::ffi::c_uint
                && (*e).seen >= 0 as ::core::ffi::c_int
                && (*e).seen != INT_MAX
            {
                (*e).seen = -(1 as ::core::ffi::c_int);
            }
        }
    }
    if !(*self_0).st.document.entry.is_null() {
        xdv_index_update(
            (*self_0).dvi,
            (*(*(*self_0).st.document.entry).saved.data).data,
            (*(*(*self_0).st.document.entry).saved.data).len,
        );
    } else {
        xdv_index_reset((*self_0).dvi);
    }
    (*self_0).max_pass_tokens = if (*self_0).process_count > 0 as ::core::ffi::c_int {
        (*get_process(self_0)).fork_time
    } else {
        0 as ::core::ffi::c_int
    };
}
unsafe extern "C" fn possible_fence(mut te: *mut trace_entry_t) -> bool {
    if (*te).seen == INT_MAX || (*te).seen == -(1 as ::core::ffi::c_int) {
        return 0 as ::core::ffi::c_int != 0;
    }
    if (*(*te).entry).saved.level as ::core::ffi::c_uint
        > FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        return 0 as ::core::ffi::c_int != 0;
    }
    return 1 as ::core::ffi::c_int != 0;
}
unsafe extern "C" fn compute_fences(
    mut self_0: *mut tex_engine,
    mut trace: ::core::ffi::c_int,
    mut offset: ::core::ffi::c_int,
) -> ::core::ffi::c_int {
    (*self_0).fence_pos = -(1 as ::core::ffi::c_int);
    if trace <= 0 as ::core::ffi::c_int || trace <= (*self_0).snapshot_barrier {
        return trace;
    }
    if (*get_process(self_0)).trace_len <= trace {
        eprintln!("[process] rollback behind the running process, starting over");
        return -1;
    }
    (*self_0).fence_pos = 0 as ::core::ffi::c_int;
    offset =
        offset - 64 as ::core::ffi::c_int & !(64 as ::core::ffi::c_int - 1 as ::core::ffi::c_int);
    if offset < (*(*self_0).trace.offset(trace as isize)).seen {
        offset = (*(*self_0).trace.offset(trace as isize)).seen;
    }
    if offset == -(1 as ::core::ffi::c_int) {
        offset = 0 as ::core::ffi::c_int;
    }
    (*self_0).fences[0 as ::core::ffi::c_int as usize].entry =
        (*(*self_0).trace.offset(trace as isize)).entry;
    (*self_0).fences[0 as ::core::ffi::c_int as usize].position = offset;
    let mut delta: ::core::ffi::c_int = 50 as ::core::ffi::c_int;
    let mut time: ::core::ffi::c_int =
        (*(*self_0).trace.offset(trace as isize)).time - 10 as ::core::ffi::c_int;
    let mut target_process: ::core::ffi::c_int = (*self_0).process_count - 1 as ::core::ffi::c_int;
    while target_process >= 0 as ::core::ffi::c_int
        && (*self_0).processes[target_process as usize].trace_len > trace
    {
        target_process -= 1 as ::core::ffi::c_int;
    }
    let mut target_trace: ::core::ffi::c_int = if target_process >= 0 as ::core::ffi::c_int {
        (*self_0).processes[target_process as usize].trace_len
    } else {
        -(1 as ::core::ffi::c_int)
    };
    while trace > target_trace && (*self_0).fence_pos < 15 as ::core::ffi::c_int {
        if trace > (*self_0).snapshot_barrier
            && (*(*self_0).trace.offset(trace as isize)).time <= time
            && possible_fence((*self_0).trace.offset(trace as isize) as *mut trace_entry_t)
                as ::core::ffi::c_int
                != 0
        {
            (*self_0).fence_pos += 1 as ::core::ffi::c_int;
            (*self_0).fences[(*self_0).fence_pos as usize].entry =
                (*(*self_0).trace.offset(trace as isize)).entry;
            (*self_0).fences[(*self_0).fence_pos as usize].position =
                (*(*self_0).trace.offset(trace as isize)).seen;
            if (*self_0).fences[(*self_0).fence_pos as usize].position == -(1 as ::core::ffi::c_int)
            {
                (*self_0).fences[(*self_0).fence_pos as usize].position = 0 as ::core::ffi::c_int;
            }
            time -= delta;
            delta *= 2 as ::core::ffi::c_int;
        }
        trace -= 1 as ::core::ffi::c_int;
    }
    return trace;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_step(
    mut self_0: *mut tex_engine,
    mut restart_if_needed: bool,
) -> bool {
    if restart_if_needed {
        prepare_process(self_0 as *mut tex_engine);
    }
    if txp_engine_get_status(self_0) as ::core::ffi::c_uint
        == DOC_RUNNING as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        let mut q: query_t = query_t {
            time: 0,
            tag: 0 as query,
            c2rust_unnamed: C2RustUnnamed {
                open: C2RustUnnamed_9 {
                    fid: 0,
                    path: ::core::ptr::null_mut::<::core::ffi::c_char>(),
                    kind: 0 as txp_file_kind,
                },
            },
        };
        let mut fd: ::core::ffi::c_int = (*get_process(self_0 as *mut tex_engine)).fd;
        if fd == -(1 as ::core::ffi::c_int) {
            return 0 as ::core::ffi::c_int != 0;
        }
        if !channel_has_pending_query((*self_0).c, fd, 10 as ::core::ffi::c_int) {
            return 0 as ::core::ffi::c_int != 0;
        }
        if !read_query(self_0 as *mut tex_engine, (*self_0).c, &raw mut q) {
            (*get_process(self_0 as *mut tex_engine)).fd = -(1 as ::core::ffi::c_int);
            if (*self_0).max_pass_tokens > 0 as ::core::ffi::c_int
                && !(*self_0).dvi.is_null()
                && xdv_index_output_started((*self_0).dvi)
            {
                (*self_0).last_total_tokens = (*self_0).max_pass_tokens;
            }
            if (*self_0).process_count == 1 as ::core::ffi::c_int {
                reap_root(self_0 as *mut tex_engine, false_0 != 0);
            }
            return 0 as ::core::ffi::c_int != 0;
        }
        touch_query_clock(self_0 as *mut tex_engine);
        answer_query(self_0 as *mut tex_engine, &raw mut q);
        channel_flush((*self_0).c, fd);
        return 1 as ::core::ffi::c_int != 0;
    }
    return 0 as ::core::ffi::c_int != 0;
}
unsafe extern "C" fn scan_entry(
    mut self_0: *mut tex_engine,
    mut e: *mut fileentry_t,
) -> ::core::ffi::c_int {
    let active = (*e).seen >= 0 as ::core::ffi::c_int
        || (*e).saved.level as ::core::ffi::c_uint
            >= FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint;
    let retargeted = if active {
        written_paths_retargeted(self_0, e)
    } else {
        let _ = written_paths_retargeted(self_0, e);
        false
    };
    if missing_file_appeared(self_0, e) {
        return 0 as ::core::ffi::c_int;
    }
    if ((*e).saved.level as ::core::ffi::c_uint)
        < FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
        || (*e).fs_stat.st_ino == 0 as __darwin_ino64_t
        || !(*e).edit_data.is_null()
    {
        return if retargeted {
            0 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
    }
    let mut st: stat = stat {
        st_dev: 0,
        st_mode: 0,
        st_nlink: 0,
        st_ino: 0,
        st_uid: 0,
        st_gid: 0,
        st_rdev: 0,
        st_atimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_mtimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_ctimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_birthtimespec: timespec {
            tv_sec: 0,
            tv_nsec: 0,
        },
        st_size: 0,
        st_blocks: 0,
        st_blksize: 0,
        st_flags: 0,
        st_gen: 0,
        st_lspare: 0,
        st_qspare: [0; 2],
    };
    let mut fs_path_buffer: [::core::ffi::c_char; 1024] = [0; 1024];
    let mut fs_path: *const ::core::ffi::c_char = lookup_path(
        self_0,
        (*e).path,
        &raw mut fs_path_buffer as *mut ::core::ffi::c_char,
        &raw mut st,
    );
    if fs_path.is_null() {
        if !(*e).fs_data.is_null() {
            tbuf_drop((*e).fs_data);
            (*e).fs_data = ::core::ptr::null_mut::<tbuf>();
            memset(
                &raw mut (*e).fs_stat as *mut ::core::ffi::c_void,
                0 as ::core::ffi::c_int,
                ::core::mem::size_of::<stat>() as size_t,
            );
            return 0 as ::core::ffi::c_int;
        }
        return if retargeted {
            0 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
    }
    if stat_same(&raw mut st, &raw mut (*e).fs_stat) {
        return if retargeted {
            0 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
    }
    (*e).fs_stat = st;
    let mut buf: *mut tbuf = tbuf_read_file(fs_path);
    if buf.is_null() {
        return if retargeted {
            0 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
    }
    let mut olen: ::core::ffi::c_int = if !(*e).fs_data.is_null() {
        (*(*e).fs_data).len as ::core::ffi::c_int
    } else {
        0 as ::core::ffi::c_int
    };
    let mut nlen: ::core::ffi::c_int = (*buf).len as ::core::ffi::c_int;
    let mut len: ::core::ffi::c_int = if olen < nlen { olen } else { nlen };
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < len
        && *(*(*e).fs_data).data.offset(i as isize) as ::core::ffi::c_int
            == *(*buf).data.offset(i as isize) as ::core::ffi::c_int
    {
        i += 1 as ::core::ffi::c_int;
    }
    if i == len && olen == nlen {
        tbuf_drop(buf);
        return if retargeted {
            0 as ::core::ffi::c_int
        } else {
            -(1 as ::core::ffi::c_int)
        };
    }
    fprintf(
        __stderrp,
        b"[scan] %s changed at byte %d\n\0" as *const u8 as *const ::core::ffi::c_char,
        (*e).path,
        i,
    );
    tbuf_drop((*e).fs_data);
    (*e).fs_data = buf;
    // TeX took a picture's size from pic_cache, which `seen` does not show.
    let measured = (*e).pic_cache.type_0 != -(1 as ::core::ffi::c_int);
    (*e).pic_cache.type_0 = -(1 as ::core::ffi::c_int);
    return if measured || retargeted { 0 as ::core::ffi::c_int } else { i };
}
pub const NOT_IN_TRANSACTION: ::core::ffi::c_int = -(2 as ::core::ffi::c_int);
/// Rollback position before the first trace entry: no process is kept.
const START_OVER: ::core::ffi::c_int = -1;
/// Drops the fences that lie behind a change of `e`: they are positions in the old text.
unsafe fn drop_fences_behind_change(
    self_0: *mut tex_engine,
    e: *mut fileentry_t,
    changed: ::core::ffi::c_int,
) {
    let mut kept = 0;
    for i in 0..((*self_0).fence_pos + 1) as usize {
        let fence = (*self_0).fences[i];
        if fence.entry != e || fence.position <= changed {
            (*self_0).fences[kept as usize] = fence;
            kept += 1;
        }
    }
    (*self_0).fence_pos = kept - 1;
}
unsafe extern "C" fn rollback_begin(mut self_0: *mut tex_engine) {
    if (*self_0).rollback.trace_len != NOT_IN_TRANSACTION {
        eprintln!("[process] nested change, starting over");
        (*self_0).rollback.trace_len = START_OVER;
        return;
    }
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        return;
    }
    (*self_0).rollback.trace_len = (*get_process(self_0)).trace_len;
    (*self_0).rollback.offset = -(1 as ::core::ffi::c_int);
    (*self_0).rollback.flush = 0 as ::core::ffi::c_int;
}
unsafe extern "C" fn rollback_end(
    mut self_0: *mut tex_engine,
    mut tracep: *mut ::core::ffi::c_int,
    mut offsetp: *mut ::core::ffi::c_int,
) -> bool {
    let mut trace_len: ::core::ffi::c_int = (*self_0).rollback.trace_len;
    (*self_0).rollback.trace_len = NOT_IN_TRANSACTION;
    if trace_len == NOT_IN_TRANSACTION {
        return false_0 != 0;
    }
    let mut p: *mut process_t = get_process(self_0);
    if trace_len == (*p).trace_len {
        if (*self_0).rollback.flush == 0 {
            return false_0 != 0;
        }
        if (*p).fd > -(1 as ::core::ffi::c_int) {
            let mut a: ask_t = ask_t {
                tag: 0 as ask,
                c2rust_unnamed: C2RustUnnamed_16 {
                    term: C2RustUnnamed_19 { pid: 0 },
                },
            };
            a.tag = C_FLSH;
            channel_write_ask((*self_0).c, (*p).fd, &raw mut a);
            channel_flush((*self_0).c, (*p).fd);
            return false_0 != 0;
        }
        if trace_len > 0 as ::core::ffi::c_int {
            trace_len -= 1 as ::core::ffi::c_int;
            revert_trace((*self_0).trace.offset(trace_len as isize) as *mut trace_entry_t);
        }
        if trace_len > 0 as ::core::ffi::c_int {
            (*self_0).rollback.offset = (*(*self_0).trace.offset(trace_len as isize)).seen;
        }
    }
    if !tracep.is_null() {
        *tracep = trace_len;
    }
    if !offsetp.is_null() {
        *offsetp = (*self_0).rollback.offset;
    }
    return true_0 != 0;
}
/// Takes in one report of what TeX has read; false when there was one. The text TeX has
/// used is known only once it waits for an answer: its next reports can be under way.
unsafe extern "C" fn process_pending_messages(mut self_0: *mut tex_engine) -> bool {
    if (*self_0).rollback.flush != 0 {
        return 1 as ::core::ffi::c_int != 0;
    }
    let mut p: *mut process_t = get_process(self_0);
    if (*p).fd == -(1 as ::core::ffi::c_int) {
        return 1 as ::core::ffi::c_int != 0;
    }
    if !channel_has_pending_query((*self_0).c, (*p).fd, 10 as ::core::ffi::c_int) {
        fprintf(
            __stderrp,
            b"[kill] worker might be stuck, killing\n\0" as *const u8 as *const ::core::ffi::c_char,
        );
        close_process(p);
    } else {
        match channel_peek_query((*self_0).c, (*p).fd) as ::core::ffi::c_uint {
            1313162579 => {
                let mut q: query_t = query_t {
                    time: 0,
                    tag: 0 as query,
                    c2rust_unnamed: C2RustUnnamed {
                        open: C2RustUnnamed_9 {
                            fid: 0,
                            path: ::core::ptr::null_mut::<::core::ffi::c_char>(),
                            kind: 0 as txp_file_kind,
                        },
                    },
                };
                if !read_query(self_0, (*self_0).c, &raw mut q) {
                    (*p).fd = -(1 as ::core::ffi::c_int);
                } else {
                    answer_query(self_0, &raw mut q);
                    return false_0 != 0;
                }
            }
            // The engine is gone.
            0 => close_process(p),
            _ => {}
        }
    }
    (*self_0).rollback.flush = 1 as ::core::ffi::c_int;
    return true_0 != 0;
}
unsafe extern "C" fn rollback_add_change(
    mut self_0: *mut tex_engine,
    mut e: *mut fileentry_t,
    mut changed: ::core::ffi::c_int,
) {
    let mut trace_len: ::core::ffi::c_int = (*self_0).rollback.trace_len;
    if trace_len == NOT_IN_TRANSACTION || trace_len == START_OVER {
        return;
    }
    drop_fences_behind_change(self_0, e, changed);
    while (*e).seen < changed && trace_len == (*get_process(self_0)).trace_len {
        if process_pending_messages(self_0) {
            return;
        }
        (*self_0).rollback.trace_len = (*get_process(self_0)).trace_len;
        trace_len = (*self_0).rollback.trace_len;
    }
    if (*e).seen < changed {
        return;
    }
    while (*e).seen >= changed && trace_len > 0 as ::core::ffi::c_int {
        trace_len -= 1;
        revert_trace((*self_0).trace.offset(trace_len as isize) as *mut trace_entry_t);
    }
    if (*e).seen >= changed || (*(*self_0).trace.offset(trace_len as isize)).entry != e {
        eprintln!("[process] the trace does not lead to the change, starting over");
        trace_len = START_OVER;
    }
    (*self_0).rollback.trace_len = trace_len;
    (*self_0).rollback.offset = changed;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_notify_file_changes(
    mut self_0: *mut tex_engine,
    mut entry: *mut fileentry_t,
    mut offset: ::core::ffi::c_int,
) {
    rollback_add_change(self_0 as *mut tex_engine, entry, offset);
}
unsafe extern "C" fn is_system_output(mut path: *const ::core::ffi::c_char) -> bool {
    if strcmp(path, b"stdout\0" as *const u8 as *const ::core::ffi::c_char)
        == 0 as ::core::ffi::c_int
    {
        return true_0 != 0;
    }
    if std::ffi::CStr::from_ptr(path).to_bytes().ends_with(b".run.xml") {
        return true_0 != 0;
    }
    let mut dot: *const ::core::ffi::c_char = strrchr(path, '.' as i32);
    if dot.is_null() {
        return false_0 != 0;
    }
    return strcmp(dot, b".log\0" as *const u8 as *const ::core::ffi::c_char)
        == 0 as ::core::ffi::c_int
        || strcmp(dot, b".xdv\0" as *const u8 as *const ::core::ffi::c_char)
            == 0 as ::core::ffi::c_int
        || strcmp(dot, b".dvi\0" as *const u8 as *const ::core::ffi::c_char)
            == 0 as ::core::ffi::c_int
        || strcmp(dot, b".pdf\0" as *const u8 as *const ::core::ffi::c_char)
            == 0 as ::core::ffi::c_int
        || strcmp(
            dot,
            b".synctex\0" as *const u8 as *const ::core::ffi::c_char,
        ) == 0 as ::core::ffi::c_int;
}
unsafe extern "C" fn reset_seen_for_respawn(mut self_0: *mut tex_engine) {
    clear_written_paths(self_0);
    let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
    let mut index: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    loop {
        e = filesystem_scan((*self_0).fs, &raw mut index);
        if e.is_null() {
            break;
        }
        (*e).seen = -(1 as ::core::ffi::c_int);
    }
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_aux_dirty(mut self_0: *mut tex_engine) -> bool {
    return (*self_0).aux_dirty;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_is_finishing(mut self_0: *mut tex_engine) -> bool {
    return (*self_0).finishing;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_start_finishing(mut self_0: *mut tex_engine) {
    (*self_0).finishing = true_0 != 0;
}
unsafe extern "C" fn respawn_from_scratch(mut self_0: *mut tex_engine) {
    while (*self_0).process_count > 0 as ::core::ffi::c_int {
        pop_process(self_0);
    }
    reset_seen_for_respawn(self_0);
    xdv_index_reset((*self_0).dvi);
    (*self_0).fence_pos = -(1 as ::core::ffi::c_int);
    prepare_process(self_0);
}
unsafe fn same_bytes(a: *mut tbuf, b: *mut tbuf) -> bool {
    !a.is_null() && !b.is_null()
        && std::slice::from_raw_parts((*a).data, (*a).len)
            == std::slice::from_raw_parts((*b).data, (*b).len)
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_finish_convergence(mut self_0: *mut tex_engine) -> bool {
    if !(*self_0).finishing {
        return false_0 != 0;
    }
    if txp_engine_get_status(self_0) as ::core::ffi::c_uint
        != DOC_TERMINATED as ::core::ffi::c_int as ::core::ffi::c_uint
    {
        return false_0 != 0;
    }
    (*self_0).finishing = false_0 != 0;
    let mut converged: bool = true_0 != 0;
    let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
    let mut index: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    loop {
        e = filesystem_scan((*self_0).fs, &raw mut index);
        if e.is_null() {
            break;
        }
        if (*e).saved.level as ::core::ffi::c_uint
            != FILE_WRITE as ::core::ffi::c_int as ::core::ffi::c_uint
            || (*e).saved.data.is_null()
        {
            continue;
        }
        if is_system_output((*e).path) || !(*e).saved.was_read {
            continue;
        }
        let mut stashed_match: bool = !(*e).edit_data.is_null()
            && (*e).edit_data_from_convergence as ::core::ffi::c_int != 0
            && (*(*e).saved.data).len == (*(*e).edit_data).len
            && memcmp(
                (*(*e).saved.data).data as *const ::core::ffi::c_void,
                (*(*e).edit_data).data as *const ::core::ffi::c_void,
                (*(*e).saved.data).len,
            ) == 0 as ::core::ffi::c_int;
        if !stashed_match && (*e).edit_data.is_null() && !(*e).fs_data.is_null() {
            stashed_match = (*(*e).saved.data).len == (*(*e).fs_data).len
                && memcmp(
                    (*(*e).saved.data).data as *const ::core::ffi::c_void,
                    (*(*e).fs_data).data as *const ::core::ffi::c_void,
                    (*(*e).saved.data).len,
                ) == 0 as ::core::ffi::c_int;
        }
        if stashed_match {
            continue;
        }
        converged = false_0 != 0;
        break;
    }
    if converged {
        fprintf(
            __stderrp,
            b"[rerun] aux byte-stable, convergence reached\n\0" as *const u8
                as *const ::core::ffi::c_char,
        );
        (*self_0).aux_dirty = false_0 != 0;
        return false_0 != 0;
    }
    // Roll back to the first access of a changed file, as an edit does, instead of
    // retypesetting the preamble; a fresh process only when no checkpoint precedes it.
    rollback_begin(self_0);
    let mut index_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    loop {
        e = filesystem_scan((*self_0).fs, &raw mut index_0);
        if e.is_null() {
            break;
        }
        if (*e).saved.level as ::core::ffi::c_uint
            != FILE_WRITE as ::core::ffi::c_int as ::core::ffi::c_uint
            || (*e).saved.data.is_null()
        {
            continue;
        }
        if is_system_output((*e).path) || !(*e).saved.was_read {
            continue;
        }
        if !(*e).edit_data.is_null() && !(*e).edit_data_from_convergence {
            continue;
        }
        // What this pass read: the stashed bytes, or the disk copy when none was stashed.
        let mut previous: *mut tbuf = if !(*e).edit_data.is_null() {
            (*e).edit_data
        } else {
            tbuf_keep((*e).fs_data)
        };
        (*e).edit_data = tbuf_from_copy(
            (*(*e).saved.data).data as *const ::core::ffi::c_void,
            (*(*e).saved.data).len,
        );
        (*e).edit_data_from_convergence = true_0 != 0;
        if !same_bytes(previous, (*e).edit_data) {
            rollback_add_change(self_0, e, 0 as ::core::ffi::c_int);
        }
        tbuf_drop(previous);
    }
    if txp_engine_end_changes(self_0) {
        prepare_process(self_0);
    } else {
        respawn_from_scratch(self_0 as *mut tex_engine);
    }
    (*self_0).aux_dirty = false_0 != 0;
    return true_0 != 0;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_begin_changes(mut self_0: *mut tex_engine) {
    rollback_begin(self_0 as *mut tex_engine);
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_detect_changes(mut self_0: *mut tex_engine) {
    crate::embedded_aux::forget_engine_keys();
    let mut e: *mut fileentry_t = ::core::ptr::null_mut::<fileentry_t>();
    let mut index: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    loop {
        e = filesystem_scan((*self_0).fs, &raw mut index);
        if e.is_null() {
            break;
        }
        let mut changed: ::core::ffi::c_int = scan_entry(self_0 as *mut tex_engine, e);
        if changed > -(1 as ::core::ffi::c_int) {
            rollback_add_change(self_0 as *mut tex_engine, e, changed);
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_scan_file(
    mut self_0: *mut tex_engine,
    mut e: *mut fileentry_t,
) {
    if ((*e).saved.level as ::core::ffi::c_uint)
        < FILE_READ as ::core::ffi::c_int as ::core::ffi::c_uint
        || (*e).fs_stat.st_ino == 0 as __darwin_ino64_t
    {
        return;
    }
    let mut edit: *mut tbuf = (*e).edit_data;
    (*e).edit_data = ::core::ptr::null_mut::<tbuf>();
    scan_entry(self_0 as *mut tex_engine, e);
    (*e).edit_data = edit;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_end_changes(mut self_0: *mut tex_engine) -> bool {
    let mut reverted: ::core::ffi::c_int = 0;
    let mut trace: ::core::ffi::c_int = 0;
    let mut offset: ::core::ffi::c_int = 0;
    if !rollback_end(
        self_0 as *mut tex_engine,
        &raw mut reverted,
        &raw mut offset,
    ) {
        return false_0 != 0;
    }
    trace = if reverted >= 0 as ::core::ffi::c_int {
        compute_fences(self_0 as *mut tex_engine, reverted, offset)
    } else {
        START_OVER
    };
    rollback_processes(self_0 as *mut tex_engine, reverted, trace);
    return true_0 != 0;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_get_status(mut self_0: *mut tex_engine) -> txp_engine_status {
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        return DOC_TERMINATED;
    }
    return (if (*get_process(self_0 as *mut tex_engine)).fd > -(1 as ::core::ffi::c_int) {
        DOC_RUNNING as ::core::ffi::c_int
    } else {
        DOC_TERMINATED as ::core::ffi::c_int
    }) as txp_engine_status;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_find_file(
    mut self_0: *mut tex_engine,
    mut path: *const ::core::ffi::c_char,
) -> *mut fileentry_t {
    return filesystem_lookup_or_create((*self_0).fs, path);
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_new(
    mut engine_path: *const ::core::ffi::c_char,
    mut inclusion_path: *const ::core::ffi::c_char,
    mut tex_name: *const ::core::ffi::c_char,
) -> *mut tex_engine {
    let mut self_0: *mut tex_engine =
        calloc(1 as size_t, ::core::mem::size_of::<tex_engine>() as size_t) as *mut tex_engine;
    if self_0.is_null() {
        abort();
    }
    (*self_0).name = strdup(tex_name);
    (*self_0).engine_path = strdup(engine_path);
    (*self_0).inclusion_path = strdup(if !inclusion_path.is_null() {
        inclusion_path
    } else {
        b"\0" as *const u8 as *const ::core::ffi::c_char
    });
    state_init(&raw mut (*self_0).st);
    (*self_0).fs = filesystem_new();
    (*self_0).log = log_new();
    (*self_0).trace = ::core::ptr::null_mut::<trace_entry_t>();
    (*self_0).trace_cap = 0 as ::core::ffi::c_int;
    (*self_0).fence_pos = -(1 as ::core::ffi::c_int);
    (*self_0).restart = log_snapshot((*self_0).log);
    (*self_0).c = channel_new();
    (*self_0).process_count = 0 as ::core::ffi::c_int;
    (*self_0).dvi = xdv_index_new();
    (*self_0).rollback.trace_len = NOT_IN_TRANSACTION;
    (*self_0).last_status = -(1 as ::core::ffi::c_int);
    (*self_0).snapshot_barrier = -(1 as ::core::ffi::c_int);
    return self_0 as *mut tex_engine;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_xdv(mut self_0: *mut tex_engine) -> *mut xdv_index {
    return (*self_0).dvi;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_document(mut self_0: *mut tex_engine) -> *mut tbuf {
    return if !(*self_0).st.document.entry.is_null() {
        (*(*self_0).st.document.entry).saved.data
    } else {
        ::core::ptr::null_mut::<tbuf>()
    };
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_synctex(mut self_0: *mut tex_engine) -> *mut tbuf {
    return if !(*self_0).st.synctex.entry.is_null() {
        (*(*self_0).st.synctex.entry).saved.data
    } else {
        ::core::ptr::null_mut::<tbuf>()
    };
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_log(mut self_0: *mut tex_engine) -> *mut tbuf {
    return if !(*self_0).log_entry.is_null() {
        (*(*self_0).log_entry).saved.data
    } else {
        ::core::ptr::null_mut::<tbuf>()
    };
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_fs(mut self_0: *mut tex_engine) -> *mut filesystem_t {
    return (*self_0).fs;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_fd(mut self_0: *mut tex_engine) -> ::core::ffi::c_int {
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        return -(1 as ::core::ffi::c_int);
    }
    return (*get_process(self_0 as *mut tex_engine)).fd;
}
// A query already read into the channel buffer leaves the socket unreadable, so poll() on
// txp_engine_fd would sleep while the engine waits for the answer.
#[no_mangle]
pub unsafe extern "C" fn txp_engine_has_buffered_query(mut self_0: *mut tex_engine) -> bool {
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        return false;
    }
    let fd: ::core::ffi::c_int = (*get_process(self_0 as *mut tex_engine)).fd;
    fd != -(1 as ::core::ffi::c_int) && channel_has_pending_query((*self_0).c, fd, 0 as ::core::ffi::c_int)
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_idle_ms(mut self_0: *mut tex_engine) -> ::core::ffi::c_int {
    let mut now: timespec = timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    clock_gettime(_CLOCK_MONOTONIC, &raw mut now);
    let mut ms: ::core::ffi::c_long = (now.tv_sec as ::core::ffi::c_long
        - (*self_0).last_query.tv_sec as ::core::ffi::c_long)
        * 1000 as ::core::ffi::c_long
        + (now.tv_nsec - (*self_0).last_query.tv_nsec) / 1000000 as ::core::ffi::c_long;
    return if ms > INT_MAX as ::core::ffi::c_long {
        INT_MAX
    } else {
        ms as ::core::ffi::c_int
    };
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_kill_running(mut self_0: *mut tex_engine) {
    if (*self_0).process_count == 0 as ::core::ffi::c_int {
        return;
    }
    close_process(get_process(self_0 as *mut tex_engine));
    if (*self_0).process_count == 1 as ::core::ffi::c_int {
        reap_root(self_0 as *mut tex_engine, true_0 != 0);
    }
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_restart(mut self_0: *mut tex_engine) {
    clear_convergence_stash(self_0 as *mut tex_engine);
    respawn_from_scratch(self_0 as *mut tex_engine);
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_running_forked(mut self_0: *mut tex_engine) -> bool {
    return (*self_0).process_count > 0 as ::core::ffi::c_int
        && (*get_process(self_0 as *mut tex_engine)).forked as ::core::ffi::c_int != 0;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_last_status(mut self_0: *mut tex_engine) -> ::core::ffi::c_int {
    return (*self_0).last_status;
}
#[no_mangle]
pub unsafe extern "C" fn txp_engine_take_barrier(mut self_0: *mut tex_engine) -> bool {
    let mut b: bool = (*self_0).barrier_pending;
    (*self_0).barrier_pending = false_0 != 0;
    return b;
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    fn proc_entry(trace_len: i32, pinned: bool, fork_time: i32) -> process_t {
        process_t {
            pid: 0,
            fd: -1,
            trace_len,
            fork_time,
            snap: 0,
            forked: true,
            pinned,
        }
    }

    #[test]
    fn decimation_preserves_root_and_pinned_begin_document() {
        let mut procs = [proc_entry(0, false, 0); 32];
        for (i, p) in procs.iter_mut().enumerate() {
            p.trace_len = 14 + i as i32;
        }
        procs[3].pinned = true;
        let keep = select_decimation_keeps(&procs);
        assert!(keep[0], "root checkpoint must survive decimation");
        assert!(keep[3], "pinned begin-document checkpoint must survive decimation");
        assert!(keep[31], "active process must survive decimation");
        let kept = keep.iter().filter(|&&k| k).count();
        assert!(kept < MAX_PROCESS as usize, "decimation must free at least one slot");
    }

    #[test]
    fn decimation_always_frees_a_slot_even_on_exponential_traces() {
        let mut procs = [proc_entry(0, false, 0); 32];
        for (i, p) in procs.iter_mut().enumerate() {
            p.trace_len = if i < 20 { 1 << i.min(28) } else { (1 << 20) + (i as i32) * 32 };
            p.pinned = i == 1;
        }
        let keep = select_decimation_keeps(&procs);
        assert!(keep[0]);
        assert!(keep[1]);
        assert!(keep[31]);
        assert!(keep.iter().filter(|&&k| k).count() < MAX_PROCESS as usize);
    }

    #[test]
    fn need_snapshot_skips_fence_replay_and_throttles_by_fork_time() {
        unsafe {
            let mut eng: tex_engine = std::mem::zeroed();
            eng.snapshot_barrier = -1;
            eng.process_count = 2;
            eng.processes[0] = proc_entry(14, true, 2_000_000);
            eng.processes[1] = proc_entry(15, false, 2_000_000);

            // Fence replay suppresses speculative snapshots, but keeps eager begin-document.
            eng.fence_pos = 0;
            assert!(!need_snapshot(&raw mut eng, 9_000_000, false));
            assert!(need_snapshot(&raw mut eng, 2_000_000, true));

            // Outside fence replay, snapshots require more than SNAPSHOT_TOKEN_INTERVAL tokens
            // since the previous checkpoint's fork_time (preventing 0-token back-to-back forks).
            eng.fence_pos = -1;
            assert!(!need_snapshot(&raw mut eng, 2_000_000, false));
            assert!(!need_snapshot(&raw mut eng, 2_000_000 + SNAPSHOT_TOKEN_INTERVAL, false));
            assert!(need_snapshot(&raw mut eng, 2_000_000 + SNAPSHOT_TOKEN_INTERVAL + 1, false));
        }
    }

    #[test]
    fn decimation_handles_small_and_all_pinned_slices() {
        assert_eq!(select_decimation_keeps(&[]), [false; 32]);
        let one = [proc_entry(5, false, 0)];
        let k1 = select_decimation_keeps(&one);
        assert!(k1[0]);
        let two = [proc_entry(5, false, 0), proc_entry(10, false, 0)];
        let k2 = select_decimation_keeps(&two);
        assert!(k2[0] && k2[1]);

        let mut all_pinned = [proc_entry(0, true, 0); 32];
        for (i, p) in all_pinned.iter_mut().enumerate() {
            p.trace_len = i as i32;
        }
        let kp = select_decimation_keeps(&all_pinned);
        assert!(kp[0] && kp[31]);
        assert!(!kp[30], "all-pinned fallback must drop index count-2");
        assert!(kp.iter().filter(|&&k| k).count() < MAX_PROCESS as usize);
    }

    #[test]
    fn begin_document_detected_with_unclamped_len_on_fence_fork() {
        unsafe {
            let mut eng: tex_engine = std::mem::zeroed();
            let main_name = b"main.tex\0";
            eng.name = main_name.as_ptr() as *mut ::core::ffi::c_char;
            let mut entry: fileentry_t = std::mem::zeroed();
            entry.path = main_name.as_ptr() as *mut ::core::ffi::c_char;
            let mut src = b"\\documentclass{article}\n\\begin{document}\nHi\n".to_vec();
            let mut buf = tbuf {
                refs: 1,
                cap: src.len(),
                len: src.len(),
                data: src.as_mut_ptr(),
            };
            let pos = b"\\documentclass{article}\n".len() as ::core::ffi::c_int;
            let avail_n = (src.len() as ::core::ffi::c_int - pos) as ssize_t;
            // Clamped n=0 (fence at pos) returns -1; passing avail_n detects \begin{document}.
            assert_eq!(begin_document_line(&raw mut eng, &raw mut entry, &raw mut buf, pos, 0), -1);
            assert_eq!(
                begin_document_line(&raw mut eng, &raw mut entry, &raw mut buf, pos, avail_n),
                pos as ssize_t
            );
        }
    }

    #[test]
    fn need_snapshot_first_checkpoint_allows_eager_before_output_and_defers_speculative() {
        unsafe {
            let dvi = xdv_index_new();
            let mut eng: tex_engine = std::mem::zeroed();
            eng.dvi = dvi;
            eng.snapshot_barrier = -1;
            eng.fence_pos = -1;
            eng.process_count = 1;
            eng.processes[0] = proc_entry(10, false, 0);

            assert!(!need_snapshot(&raw mut eng, 9_000_000, false));
            assert!(need_snapshot(&raw mut eng, 100, true));

            let preamble: [u8; 15] = [247, 7, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 3, 232, 0];
            xdv_index_update(dvi, preamble.as_ptr(), preamble.len());
            assert!(!need_snapshot(&raw mut eng, SNAPSHOT_TOKEN_INTERVAL, false));
            assert!(need_snapshot(&raw mut eng, SNAPSHOT_TOKEN_INTERVAL + 1, false));

            eng.snapshot_barrier = 10;
            assert!(!need_snapshot(&raw mut eng, 100, true));
            assert!(!need_snapshot(&raw mut eng, 9_000_000, false));

            xdv_index_free(dvi);
        }
    }

    #[test]
    fn compute_fences_skips_positions_at_or_before_snapshot_barrier() {
        unsafe {
            let mut entries: [fileentry_t; 5] = std::mem::zeroed();
            for entry in &mut entries {
                entry.saved.level = FILE_READ;
            }
            let mut trace: [trace_entry_t; 5] = std::mem::zeroed();
            for (i, slot) in trace.iter_mut().enumerate() {
                slot.entry = &raw mut entries[i];
                slot.seen = 0;
                slot.time = (i as i32 + 1) * 1_000;
            }

            let mut eng: tex_engine = std::mem::zeroed();
            eng.trace = trace.as_mut_ptr();
            eng.trace_cap = trace.len() as i32;
            eng.process_count = 1;
            eng.processes[0] = proc_entry(5, false, 0);
            eng.snapshot_barrier = 2;

            assert_eq!(compute_fences(&raw mut eng, 2, 128), 2);
            assert_eq!(eng.fence_pos, -1);

            assert_eq!(compute_fences(&raw mut eng, 4, 128), -1);
            assert_eq!(eng.fence_pos, 1);
            assert_eq!(eng.fences[0].entry, &raw mut entries[4]);
            assert_eq!(eng.fences[1].entry, &raw mut entries[3]);
        }
    }

    #[test]
    fn adaptive_snapshot_interval_preserves_short_docs_and_scales_for_long_docs() {
        assert_eq!(snapshot_token_interval(0, 0), SNAPSHOT_TOKEN_INTERVAL);
        assert_eq!(snapshot_token_interval(3_200_000, 0), SNAPSHOT_TOKEN_INTERVAL);
        assert_eq!(snapshot_token_interval(1_000_000, 6_400_000), SNAPSHOT_TOKEN_INTERVAL);
        assert_eq!(snapshot_token_interval(320_000_000, 0), 10_000_000);
        assert_eq!(snapshot_token_interval(100_000, 320_000_000), 5_000_000);

        let simulate = |total_tokens: i32, last_total_tokens: i32| -> usize {
            unsafe {
                let dvi = xdv_index_new();
                let preamble: [u8; 15] = [247, 7, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 3, 232, 0];
                xdv_index_update(dvi, preamble.as_ptr(), preamble.len());
                let mut eng: tex_engine = std::mem::zeroed();
                eng.dvi = dvi;
                eng.snapshot_barrier = -1;
                eng.fence_pos = -1;
                eng.last_total_tokens = last_total_tokens;
                eng.process_count = 1;
                eng.processes[0] = proc_entry(1, false, 0);
                let mut forks = 0usize;
                let mut t = 0i32;
                while t < total_tokens {
                    t = t.saturating_add(50_000).min(total_tokens);
                    let cur = (eng.process_count - 1) as usize;
                    eng.processes[cur].trace_len += 1;
                    if need_snapshot(&raw mut eng, t, false) {
                        forks += 1;
                        if eng.process_count == MAX_PROCESS as i32 {
                            eng.processes[0] = eng.processes[cur - 1];
                            eng.processes[1] = eng.processes[cur];
                            eng.process_count = 2;
                        }
                        let next = eng.process_count as usize;
                        eng.processes[next - 1].fork_time = t;
                        eng.processes[next] = proc_entry(eng.processes[next - 1].trace_len, false, t);
                        eng.process_count += 1;
                    }
                }
                assert!(
                    need_snapshot(&raw mut eng, total_tokens, true),
                    "eager checkpoints must stay intact"
                );
                xdv_index_free(dvi);
                forks
            }
        };

        let cold_long = simulate(300_000_000, 0);
        let warm_long = simulate(300_000_000, 300_000_000);
        assert!(cold_long < 250, "cold long run should not fork thousands of times (got {cold_long})");
        assert!(warm_long <= 80, "warm long run should take ~64 checkpoints (got {warm_long})");
        assert_eq!(
            simulate(1_000_000, 1_000_000),
            simulate(1_000_000, 0),
            "short docs must keep 100k token density"
        );
    }
}

#[cfg(test)]
mod command_line_tests {
    use super::*;

    #[test]
    fn only_the_engine_gets_the_variables_that_are_for_it() {
        let script = c"[ $TEXPRESSO_FD -gt 2 ] && [ -n \"$PATH\" ]";
        let mut args = [c"/bin/sh", c"-c", script].map(|arg| arg.as_ptr().cast_mut()).to_vec();
        args.push(::core::ptr::null_mut());
        let (mut fd, mut status) = (-1, -1);
        unsafe {
            let pid = exec_xelatex_generic(args.as_mut_ptr(), &raw mut fd);
            assert_eq!(waitpid(pid, &raw mut status, 0), pid);
            close(fd);
        }
        assert_eq!(status, 0);
        assert_eq!(std::env::var_os("TEXPRESSO_FD"), None);
    }

    #[test]
    fn a_main_file_that_starts_with_a_hyphen_is_not_an_option() {
        let argument = |name: &std::ffi::CStr| unsafe { file_argument(name.as_ptr()) };
        assert_eq!(argument(c"-draft.tex").as_c_str(), c"./-draft.tex");
        assert_eq!(argument(c"-texpresso").as_c_str(), c"./-texpresso");
        for name in [c"main.tex", c"a-b.tex", c"./-draft.tex"] {
            assert_eq!(argument(name).as_c_str(), name);
        }
    }
}

#[cfg(test)]
mod disk_change_tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn a_missing_file_that_appears_and_a_measured_picture_rerun_from_their_start() {
        unsafe {
            let file = std::env::temp_dir().join(format!("pitex-disk-change-{}.tex", std::process::id()));
            let _ = std::fs::remove_file(&file);
            let path = CString::new(file.to_str().unwrap()).unwrap();
            let mut eng: tex_engine = std::mem::zeroed();
            let mut entry: fileentry_t = std::mem::zeroed();
            entry.path = path.as_ptr();
            entry.pic_cache.type_0 = -1;
            entry.seen = INT_MAX;
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), -1);
            std::fs::write(&file, "one two").unwrap();
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), 0);
            // TeX can read it before the next scan, behind the place where it was missing.
            entry.saved.level = FILE_READ;
            entry.fs_data = tbuf_read_file(path.as_ptr());
            stat(path.as_ptr(), &raw mut entry.fs_stat);
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), 0);
            tbuf_drop(entry.fs_data);
            entry.fs_data = ::core::ptr::null_mut();
            entry.saved.level = FILE_NONE;
            // A font that the engine opens itself was there all along.
            stat(path.as_ptr(), &raw mut entry.fs_stat);
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), -1);

            entry.seen = 0;
            entry.saved.level = FILE_READ;
            entry.fs_data = tbuf_read_file(path.as_ptr());
            std::fs::write(&file, "one three").unwrap();
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), 5, "text changes at its first new byte");
            entry.pic_cache.type_0 = 0;
            entry.fs_stat = std::mem::zeroed();
            entry.fs_stat.st_ino = 1;
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), -1, "the same bytes again");
            std::fs::write(&file, "one threads").unwrap();
            assert_eq!(scan_entry(&raw mut eng, &raw mut entry), 0, "TeX measured the whole picture");
            tbuf_drop(entry.fs_data);
            std::fs::remove_file(&file).unwrap();
        }
    }
}

#[cfg(test)]
mod external_font_tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn external_font_path_filters_only_non_project_absolute_fonts() {
        unsafe {
            let sys_otf = CString::new("/System/Library/Fonts/Helvetica.ttc").unwrap();
            assert!(is_external_font_path(sys_otf.as_ptr(), TXP_KIND_OPEN_TYPE));
            assert!(is_external_font_path(sys_otf.as_ptr(), TXP_KIND_TRUE_TYPE));
            assert!(is_external_font_path(sys_otf.as_ptr(), TXP_KIND_TYPE1));
            assert!(!is_external_font_path(sys_otf.as_ptr(), TXP_KIND_TEX));

            let rel = CString::new("fonts/custom.otf").unwrap();
            assert!(!is_external_font_path(rel.as_ptr(), TXP_KIND_OPEN_TYPE));

            let traversal = CString::new("/System/Library/Fonts/../foo.otf").unwrap();
            assert!(!is_external_font_path(traversal.as_ptr(), TXP_KIND_OPEN_TYPE));

            let cwd = std::env::current_dir().unwrap();
            let local = CString::new(cwd.join("fonts/local.otf").to_str().unwrap()).unwrap();
            assert!(!is_external_font_path(local.as_ptr(), TXP_KIND_OPEN_TYPE));
        }
    }
}

#[cfg(test)]
mod handshake_tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn prepare_process_propagates_handshake_failure_cleanly() {
        unsafe {
            let engine_bin = CString::new("/usr/bin/false").unwrap();
            let empty = CString::new("").unwrap();
            let tex_name = CString::new("main.tex").unwrap();
            let eng = txp_engine_new(engine_bin.as_ptr(), empty.as_ptr(), tex_name.as_ptr());
            assert!(!txp_engine_step(eng, true));
            assert_eq!(txp_engine_get_status(eng), DOC_TERMINATED);
            assert_ne!(txp_engine_last_status(eng), 0);
            txp_engine_free(eng);
        }
    }
}

#[cfg(test)]
mod live_session_tests {
    use super::*;

    /// An engine whose only process is a socket held by the test and a program to signal.
    struct Session {
        eng: *mut tex_engine,
        peer: libc::c_int,
        program: std::process::Child,
    }

    impl Session {
        unsafe fn new() -> Session {
            let eng = txp_engine_new(c"/usr/bin/false".as_ptr(), c"".as_ptr(), c"main.tex".as_ptr());
            let mut fds: [libc::c_int; 2] = [-1; 2];
            assert_eq!(libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()), 0);
            let program = std::process::Command::new("sleep").arg("600").spawn().unwrap();
            touch_query_clock(eng);
            (*eng).process_count = 1;
            (*eng).processes[0].fd = fds[0];
            (*eng).processes[0].pid = program.id() as libc::c_int;
            Session { eng, peer: fds[1], program }
        }
        /// A file with this text that TeX has open as `fid` and has read up to `seen`.
        unsafe fn open(&self, name: &std::ffi::CStr, fid: usize, text: &str, seen: libc::c_int) -> *mut fileentry_t {
            let e = txp_engine_find_file(self.eng, name.as_ptr());
            (*e).edit_data = tbuf_from_copy(text.as_ptr().cast(), text.len());
            log_fileentry((*self.eng).log, e);
            log_filecell((*self.eng).log, &raw mut (*self.eng).st.table[fid]);
            (*e).saved.level = FILE_READ;
            (*e).saved.was_read = true;
            (*self.eng).st.table[fid].entry = e;
            record_seen(self.eng, e, 0, 0);
            record_seen(self.eng, e, seen, 0);
            e
        }
        unsafe fn ask(&self, mut q: query_t) {
            answer_query(self.eng, &raw mut q);
            channel_flush((*self.eng).c, (*self.eng).processes[0].fd);
        }
        unsafe fn received(&self) -> Vec<u8> {
            let mut buf = [0u8; 64];
            let n = libc::recv(self.peer, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT);
            buf[..n.max(0) as usize].to_vec()
        }
    }

    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                txp_engine_free(self.eng);
                libc::close(self.peer);
            }
            let _ = self.program.kill();
            let _ = self.program.wait();
        }
    }

    fn query(tag: query, c2rust_unnamed: C2RustUnnamed) -> query_t {
        query_t { time: 0, tag, c2rust_unnamed }
    }
    fn read(fid: libc::c_int, pos: libc::c_int, size: libc::c_int) -> query_t {
        query(Q_READ, C2RustUnnamed { read: C2RustUnnamed_8 { fid, pos, size } })
    }

    #[test]
    fn a_change_drops_the_fences_behind_it_and_keeps_the_others() {
        unsafe {
            let s = Session::new();
            let part = s.open(c"part.tex", 1, "part", 4);
            let main = s.open(c"main.tex", 0, &"m".repeat(200), 10);
            for (i, (entry, position)) in [(main, 150), (part, 150), (main, 90), (main, 80)].into_iter().enumerate() {
                (*s.eng).fences[i] = fence_t { entry, position };
            }
            (*s.eng).fence_pos = 3;
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, main, 90);
            let left: Vec<_> = (*s.eng).fences[..((*s.eng).fence_pos + 1) as usize]
                .iter().map(|f| (f.entry == main, f.position)).collect();
            assert_eq!(left, [(false, 150), (true, 90), (true, 80)]);
        }
    }

    #[test]
    fn the_engine_reads_on_past_a_fence_that_lies_behind_it() {
        unsafe {
            let s = Session::new();
            let main = s.open(c"main.tex", 0, "0123456789abcdef", 0);
            let part = s.open(c"part.tex", 1, "part", 0);
            let fences = [(part, 2), (main, 14), (main, 3), (main, 2)];
            for (i, (entry, position)) in fences.into_iter().enumerate() {
                (*s.eng).fences[i] = fence_t { entry, position };
            }
            (*s.eng).fence_pos = 3;
            s.ask(read(0, 10, 100));
            // Up to the next fence that is still ahead.
            assert_eq!(s.received(), b"READ\x04\0\0\0abcd");
            assert_eq!((*s.eng).fence_pos, 1);
            s.ask(query(Q_SEEN, C2RustUnnamed { seen: C2RustUnnamed_3 { fid: 0, pos: 16 } }));
            assert_eq!((*s.eng).fence_pos, 0);
            assert_eq!((*main).seen, 16);
            assert_eq!(txp_engine_get_status(s.eng), DOC_RUNNING);
        }
    }

    #[test]
    fn a_file_written_anew_keeps_its_old_text_for_the_input_that_reads_it() {
        unsafe {
            let s = Session::new();
            let part = s.open(c"part.tex", 1, "old text", 0);
            let open = |tag, fid| s.ask(query(tag, C2RustUnnamed {
                open: C2RustUnnamed_9 { fid, path: c"part.tex".as_ptr() as *mut _, kind: TXP_KIND_TEX },
            }));
            let write = |fid, text: &str| s.ask(query(Q_APND, C2RustUnnamed {
                apnd: C2RustUnnamed_7 { fid, size: text.len() as libc::c_int, buf: text.as_ptr() as *mut _ },
            }));
            let close = |fid| s.ask(query(Q_CLOS, C2RustUnnamed { clos: C2RustUnnamed_6 { fid } }));
            let text = |fid, pos| {
                s.received();
                s.ask(read(fid, pos, 100));
                String::from_utf8(s.received()[8..].to_vec()).unwrap()
            };
            assert_eq!(text(1, 0), "old text");
            let before = log_snapshot((*s.eng).log);
            open(Q_OPWR, 2);
            // An edit of the old text must lead back to a point before it was kept.
            assert_eq!((*part).seen, 8);
            write(2, "new");
            open(Q_OPRD, 3);
            assert_eq!(text(3, 0), "", "the C library has not written an open block yet");
            close(2);
            assert_eq!((text(1, 4), text(3, 0)), ("text".to_string(), "new".to_string()));
            let between = log_snapshot((*s.eng).log);
            open(Q_OPWR, 2);
            write(2, "a text that is longer");
            close(2);
            assert_eq!((text(1, 4), text(3, 1)), ("text".to_string(), "ew".to_string()));
            assert_eq!(text(1, 8), "hat is longer", "behind its block an input sees what the file holds now");
            log_rollback((*s.eng).log, between);
            assert_eq!((text(1, 4), text(3, 0)), ("text".to_string(), "new".to_string()));
            assert_eq!(text(1, 8), "");
            log_rollback((*s.eng).log, before);
            assert_eq!(text(1, 0), "old text");
            assert_eq!((*(*s.eng).st.table.as_ptr().add(1)).read, ::core::ptr::null_mut());
            assert_eq!(txp_engine_get_status(s.eng), DOC_RUNNING);
        }
    }

    #[test]
    fn a_change_finds_all_that_tex_has_read_before_it_waits() {
        unsafe {
            let s = Session::new();
            let main = s.open(c"main.tex", 0, "0123456789", 1);
            let report = |pos| [Q_SEEN, 0, 0, pos].map(u32::to_ne_bytes).concat();
            let waits = [Q_CLOS, 0, 0].map(u32::to_ne_bytes).concat();
            let sent = [report(3), report(8), waits].concat();
            assert_eq!(libc::write(s.peer, sent.as_ptr().cast(), sent.len()), sent.len() as isize);
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, main, 5);
            assert!((*main).seen < 5, "{}", (*main).seen);
            assert!((*s.eng).rollback.trace_len < (*get_process(s.eng)).trace_len);
        }
    }

    #[test]
    fn any_change_of_a_file_leads_back_behind_the_question_for_its_size() {
        unsafe {
            let s = Session::new();
            let part = s.open(c"part.pdf", 1, "0123456789", 0);
            s.ask(query(Q_SIZE, C2RustUnnamed { size: C2RustUnnamed_5 { fid: 1 } }));
            assert_eq!(s.received(), b"SIZE\x0a\0\0\0");
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, part, 9);
            assert!((*part).seen < 9, "{}", (*part).seen);
        }
    }

    #[test]
    fn a_picture_that_changed_before_tex_came_to_it_is_measured_again() {
        unsafe {
            let s = Session::new();
            let file = std::env::temp_dir().join(format!("pitex-measured-{}.png", std::process::id()));
            let path = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
            let path = path.as_ptr() as *mut _;
            let measured = || {
                s.ask(query(Q_OPRD, C2RustUnnamed { open: C2RustUnnamed_9 { fid: 1, path, kind: TXP_KIND_PICT } }));
                s.ask(query(Q_CLOS, C2RustUnnamed { clos: C2RustUnnamed_6 { fid: 1 } }));
                while !s.received().is_empty() {}
                s.ask(query(Q_GPIC, C2RustUnnamed { gpic: C2RustUnnamed_1 { path, type_0: 0, page: 0 } }));
                s.received().starts_with(&A_GPIC.to_le_bytes())
            };
            std::fs::write(&file, "small").unwrap();
            let before = log_snapshot((*s.eng).log);
            assert!(!measured());
            let cache = pic_cache { type_0: 0, page: 0, bounds: [0., 0., 10., 10.] };
            s.ask(query(Q_SPIC, C2RustUnnamed { spic: C2RustUnnamed_0 { path, cache } }));
            assert!(measured());
            // An edit in front of the picture leads back to here; then the picture changes too.
            log_rollback((*s.eng).log, before);
            std::fs::write(&file, "larger").unwrap();
            let e = txp_engine_find_file(s.eng, path);
            assert_eq!(scan_entry(s.eng, e), -1, "TeX has not opened it again yet");
            assert!(!measured());
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[test]
    fn a_file_written_many_times_keeps_only_the_texts_in_use() {
        unsafe {
            let s = Session::new();
            let part = s.open(c"part.tex", 1, "old text", 0);
            s.ask(read(1, 0, 100));
            let first = tbuf_keep((*part).edit_data);
            let mut last = ::core::ptr::null_mut::<tbuf>();
            for _ in 0..100 {
                s.ask(query(Q_OPWR, C2RustUnnamed {
                    open: C2RustUnnamed_9 { fid: 2, path: c"part.tex".as_ptr() as *mut _, kind: TXP_KIND_TEX },
                }));
                s.ask(query(Q_CLOS, C2RustUnnamed { clos: C2RustUnnamed_6 { fid: 2 } }));
                if !last.is_null() {
                    assert_eq!((*last).refs, 1, "only this test holds the text before");
                    tbuf_drop(last);
                }
                last = tbuf_keep((*part).saved.data);
                s.received();
            }
            tbuf_drop(last);
            // The entry, the open input and this test.
            assert_eq!((*first).refs, 3);
            tbuf_drop(first);
        }
    }

    #[test]
    fn a_query_that_does_not_fit_stops_the_engine_and_not_the_driver() {
        use std::os::unix::process::ExitStatusExt;
        let open = |tag, fid| query(tag, C2RustUnnamed {
            open: C2RustUnnamed_9 { fid, path: c"other.tex".as_ptr() as *mut _, kind: TXP_KIND_TEX },
        });
        let fid = |tag, fid| query(tag, C2RustUnnamed { clos: C2RustUnnamed_6 { fid } });
        let append = |fid| query(Q_APND, C2RustUnnamed {
            apnd: C2RustUnnamed_7 { fid, size: 0, buf: ::core::ptr::null_mut() },
        });
        let seen = |fid| query(Q_SEEN, C2RustUnnamed { seen: C2RustUnnamed_3 { fid, pos: 1 } });
        let mut queries = vec![
            open(Q_OPRD, 0), open(Q_OPWR, 0), read(0, 5, 1), read(0, -1, 1), read(0, 0, -1), append(0),
        ];
        for bad in [1, -2, MAX_FILES] {
            queries.extend([read(bad, 0, 1), append(bad), seen(bad)]);
            queries.extend([Q_CLOS, Q_SIZE, Q_MTIM].map(|tag| fid(tag, bad)));
        }
        queries.extend([open(Q_OPRD, -1), open(Q_OPWR, MAX_FILES)]);
        for q in queries {
            unsafe {
                let mut s = Session::new();
                let main = s.open(c"main.tex", 0, "text", 2);
                s.ask(q);
                assert_eq!(txp_engine_get_status(s.eng), DOC_TERMINATED, "{:x} {}", q.tag, q.c2rust_unnamed.clos.fid);
                assert_eq!(s.received(), b"");
                assert_eq!(s.program.wait().unwrap().signal(), Some(libc::SIGTERM));
                // What the driver does next leaves nothing of the broken run.
                txp_engine_restart(s.eng);
                assert_eq!((*main).seen, -1);
                assert_eq!((*main).saved.level, FILE_NONE);
                assert!((*s.eng).st.table[0].entry.is_null());
            }
        }
    }

    #[test]
    fn an_edit_that_meets_an_engine_that_is_gone_starts_a_new_run() {
        unsafe {
            let s = Session::new();
            let main = s.open(c"main.tex", 0, "text", 2);
            libc::shutdown(s.peer, libc::SHUT_RDWR);
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, main, 3);
            assert!(txp_engine_end_changes(s.eng));
            assert_eq!((*s.eng).process_count, 0);
            assert_eq!((*main).seen, -1);
        }
    }

    #[test]
    fn a_rollback_after_a_long_pause_starts_the_watchdog_anew() {
        unsafe {
            let s = Session::new();
            let main = s.open(c"main.tex", 0, "text", 2);
            (*s.eng).last_query.tv_sec -= 3600;
            assert!(txp_engine_idle_ms(s.eng) > 3_000_000);
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, main, 1);
            assert!(txp_engine_end_changes(s.eng));
            assert!(txp_engine_idle_ms(s.eng) < 1_000_000);
        }
    }

    #[test]
    fn a_trace_that_does_not_lead_to_the_change_starts_a_new_run() {
        unsafe {
            let s = Session::new();
            let main = s.open(c"main.tex", 0, "text", 2);
            let other = s.open(c"other.tex", 1, "text", 2);
            (*other).seen = 4;
            (*s.eng).processes[0].trace_len = 1;
            txp_engine_begin_changes(s.eng);
            txp_engine_notify_file_changes(s.eng, other, 1);
            txp_engine_notify_file_changes(s.eng, main, 1);
            assert!(txp_engine_end_changes(s.eng));
            assert_eq!((*s.eng).process_count, 0);
            assert_eq!(((*main).seen, (*other).seen), (-1, -1));
        }
    }

    #[test]
    fn symlink_retarget_and_replacement_invalidate_cache_while_preserving_canonical_dedup() {
        use std::os::unix::fs::symlink;
        unsafe {
            let root = std::env::temp_dir().join(format!(
                "pitex-r22p08-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let versions = root.join("versions");
            let run1 = root.join("run1");
            let run2 = root.join("run2");
            std::fs::create_dir_all(&versions).unwrap();
            std::fs::create_dir_all(&run1).unwrap();
            std::fs::create_dir_all(&run2).unwrap();
            std::fs::write(versions.join("old.tex"), "old text").unwrap();
            std::fs::write(versions.join("new.tex"), "new text").unwrap();
            std::fs::write(versions.join("old.png"), "old png").unwrap();
            std::fs::write(versions.join("new.png"), "new png").unwrap();
            std::fs::write(run1.join("a.png"), "run1 fig").unwrap();
            std::fs::write(run2.join("a.png"), "run2 fig").unwrap();
            let part = root.join("part.tex");
            let figure = root.join("figure.png");
            let figs = root.join("figs");
            symlink("versions/old.tex", &part).unwrap();
            symlink("versions/old.png", &figure).unwrap();
            symlink("run1", &figs).unwrap();

            let c_str = |p: &std::path::Path| {
                std::ffi::CString::new(p.to_str().unwrap()).unwrap()
            };
            let part_c = c_str(&part);
            let old_tex_c = c_str(&versions.join("old.tex"));
            let figure_c = c_str(&figure);
            let figs_a_c = c_str(&figs.join("a.png"));

            let s = Session::new();
            let open_read = |fid, path: &std::ffi::CString, kind| {
                s.ask(query(
                    Q_OPRD,
                    C2RustUnnamed {
                        open: C2RustUnnamed_9 {
                            fid,
                            path: path.as_ptr() as *mut _,
                            kind,
                        },
                    },
                ));
                while !s.received().is_empty() {}
            };
            let close_fid = |fid| {
                s.ask(query(Q_CLOS, C2RustUnnamed { clos: C2RustUnnamed_6 { fid } }));
                while !s.received().is_empty() {}
            };

            open_read(1, &part_c, TXP_KIND_TEX);
            let e_via_link = (*s.eng).st.table[1].entry;
            open_read(2, &old_tex_c, TXP_KIND_TEX);
            let e_via_target = (*s.eng).st.table[2].entry;
            assert_eq!(e_via_link, e_via_target, "symlink and target must share one canonical entry");
            (*e_via_target).edit_data = tbuf_from_copy(b"unsaved".as_ptr().cast(), 7);
            s.ask(read(1, 0, 100));
            assert_eq!(s.received(), b"READ\x07\0\0\0unsaved");
            close_fid(1);
            close_fid(2);

            open_read(1, &figure_c, TXP_KIND_PICT);
            let e_fig = (*s.eng).st.table[1].entry;
            close_fid(1);
            open_read(1, &figs_a_c, TXP_KIND_PICT);
            let e_dir_fig = (*s.eng).st.table[1].entry;
            close_fid(1);

            let trace_before = (*get_process(s.eng)).trace_len;
            txp_engine_begin_changes(s.eng);
            txp_engine_detect_changes(s.eng);
            assert_eq!((*s.eng).rollback.trace_len, trace_before);
            assert!(!txp_engine_end_changes(s.eng));

            let relink = |link: &std::path::Path, target: &str| {
                let tmp = link.with_extension("new");
                let _ = std::fs::remove_file(&tmp);
                symlink(target, &tmp).unwrap();
                std::fs::rename(&tmp, link).unwrap();
            };
            relink(&part, "versions/new.tex");
            crate::embedded_aux::forget_engine_keys();
            assert_eq!(scan_entry(s.eng, e_via_link), 0);

            relink(&figure, "versions/new.png");
            crate::embedded_aux::forget_engine_keys();
            assert_eq!(scan_entry(s.eng, e_fig), 0);

            relink(&figs, "run2");
            crate::embedded_aux::forget_engine_keys();
            assert_eq!(scan_entry(s.eng, e_dir_fig), 0);

            open_read(1, &part_c, TXP_KIND_TEX);
            let e_new_link = (*s.eng).st.table[1].entry;
            close_fid(1);
            std::fs::rename(versions.join("new.tex"), &part).unwrap();
            crate::embedded_aux::forget_engine_keys();
            assert_eq!(scan_entry(s.eng, e_new_link), 0);

            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[test]
    fn fileentry_layout_matches_across_driver_modules() {
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_fs::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_state::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::size_of::<fileentry_s>(),
            ::core::mem::size_of::<crate::driver_main::fileentry_s>()
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, saved),
            ::core::mem::offset_of!(crate::driver_main::fileentry_s, saved)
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
            ::core::mem::offset_of!(fileentry_s, seen),
            ::core::mem::offset_of!(crate::driver_main::fileentry_s, seen)
        );
        assert_eq!(
            ::core::mem::offset_of!(fileentry_s, debug_rollback_invalidation),
            ::core::mem::offset_of!(crate::driver_main::fileentry_s, debug_rollback_invalidation)
        );
    }

    #[test]
    fn r26i01_was_read_and_run_xml_convergence() {
        unsafe {
            assert!(is_system_output(c"main.run.xml".as_ptr()));
            assert!(is_system_output(c"sub/paper.run.xml".as_ptr()));
            assert!(is_system_output(c"main.log".as_ptr()));
            assert!(is_system_output(c"stdout".as_ptr()));
            assert!(!is_system_output(c"main.xml".as_ptr()));
            assert!(!is_system_output(c"main.aux".as_ptr()));
            assert!(!is_system_output(c"main.idx".as_ptr()));
            assert!(!is_system_output(c"custom.dat".as_ptr()));

            let open_file = |s: &Session, tag, fid, path: &std::ffi::CStr, kind| {
                s.ask(query(
                    tag,
                    C2RustUnnamed {
                        open: C2RustUnnamed_9 {
                            fid,
                            path: path.as_ptr() as *mut _,
                            kind,
                        },
                    },
                ));
                while !s.received().is_empty() {}
            };
            let append_file = |s: &Session, fid, text: &str| {
                s.ask(query(
                    Q_APND,
                    C2RustUnnamed {
                        apnd: C2RustUnnamed_7 {
                            fid,
                            buf: text.as_ptr() as *mut _,
                            size: text.len() as libc::c_int,
                        },
                    },
                ));
                while !s.received().is_empty() {}
            };
            let close_file = |s: &Session, fid| {
                s.ask(query(Q_CLOS, C2RustUnnamed { clos: C2RustUnnamed_6 { fid } }));
                while !s.received().is_empty() {}
            };

            // 1. Write-only files (.idx, .bcf, .run.xml) never set was_read and do not
            //    trigger a convergence rerun or rollback.
            {
                let s = Session::new();
                for (fid, name, payload) in [
                    (1, c"r26i01_writeonly.idx", "\\indexentry{a}{1}\n"),
                    (2, c"r26i01_writeonly.bcf", "<bcf/>\n"),
                    (3, c"r26i01_writeonly.run.xml", "<requests/>\n"),
                ] {
                    open_file(&s, Q_OPWR, fid, name, TXP_KIND_TEX);
                    append_file(&s, fid, payload);
                    let e = (*s.eng).st.table[fid as usize].entry;
                    assert!(!(*e).saved.was_read);
                    close_file(&s, fid);
                }
                assert!(txp_engine_aux_dirty(s.eng));
                let saved_fd = (*s.eng).processes[0].fd;
                (*s.eng).processes[0].fd = -1;
                txp_engine_start_finishing(s.eng);
                assert!(!txp_engine_finish_convergence(s.eng));
                (*s.eng).processes[0].fd = saved_fd;
            }

            // 2. Probing a missing file (e.g. \IfFileExists{custom.dat}) via Q_OPRD marks
            //    was_read = true; writing it later in the pass triggers convergence and stashes
            //    edit_data so the next pass reads it back.
            {
                let s = Session::new();
                let custom = c"r26i01_nonexistent_custom.dat";
                open_file(&s, Q_OPRD, 1, custom, TXP_KIND_TEX);
                let e_probed = txp_engine_find_file(s.eng, custom.as_ptr());
                assert!((*e_probed).saved.was_read);

                // Also verify bare-name probe marks the default-extension entry (e_ext).
                let bare = c"r26i01_nonexistent_bare";
                let bare_tex = c"r26i01_nonexistent_bare.tex";
                open_file(&s, Q_OPRD, 1, bare, TXP_KIND_TEX);
                let e_bare_ext = txp_engine_find_file(s.eng, bare_tex.as_ptr());
                assert!((*e_bare_ext).saved.was_read);

                // Write to the probed custom.dat and finish convergence -> must request rerun.
                open_file(&s, Q_OPWR, 2, custom, TXP_KIND_TEX);
                append_file(&s, 2, "GENERATEDV1\n");
                close_file(&s, 2);
                assert!((*e_probed).saved.was_read);
                let saved_fd = (*s.eng).processes[0].fd;
                (*s.eng).processes[0].fd = -1;
                txp_engine_start_finishing(s.eng);
                assert!(txp_engine_finish_convergence(s.eng));
                assert!(!(*e_probed).edit_data.is_null());
                assert!((*e_probed).edit_data_from_convergence);
                libc::close(saved_fd);
            }

            // 3. Write-then-read in the same pass marks was_read = true while keeping FILE_WRITE,
            //    and log_rollback restores was_read back to false.
            {
                let s = Session::new();
                let path = c"r26i01_write_then_read.dat";
                open_file(&s, Q_OPWR, 1, path, TXP_KIND_TEX);
                append_file(&s, 1, "HELLO");
                let e = (*s.eng).st.table[1].entry;
                assert!(!(*e).saved.was_read);
                let snap = log_snapshot((*s.eng).log);
                open_file(&s, Q_OPRD, 2, path, TXP_KIND_TEX);
                assert!((*e).saved.was_read);
                assert_eq!((*e).saved.level, FILE_WRITE);
                log_rollback((*s.eng).log, snap);
                assert!(!(*e).saved.was_read);
            }

            // 4. Warm-edit invalidation: updated write-only .idx/.bcf/.run.xml alongside
            //    byte-stable read .aux/.dat converge immediately without stashing write-only
            //    files; when a read custom.dat changes on a warm edit, only custom.dat is
            //    stashed and triggers convergence.
            {
                let s = Session::new();
                let aux = c"r26i01_warm.aux";
                let dat = c"r26i01_warm.dat";
                let idx = c"r26i01_warm.idx";
                let bcf = c"r26i01_warm.bcf";
                let rxml = c"r26i01_warm.run.xml";

                let e_aux = txp_engine_find_file(s.eng, aux.as_ptr());
                (*e_aux).edit_data = tbuf_from_copy(b"AUXV1".as_ptr().cast(), 5);
                (*e_aux).edit_data_from_convergence = true;
                let e_dat = txp_engine_find_file(s.eng, dat.as_ptr());
                (*e_dat).edit_data = tbuf_from_copy(b"DATV1".as_ptr().cast(), 5);
                (*e_dat).edit_data_from_convergence = true;

                open_file(&s, Q_OPRD, 1, aux, TXP_KIND_TEX);
                close_file(&s, 1);
                open_file(&s, Q_OPRD, 1, dat, TXP_KIND_TEX);
                close_file(&s, 1);

                for (fid, name, payload) in [
                    (1, aux, "AUXV1"),
                    (2, dat, "DATV1"),
                    (3, idx, "\\indexentry{warm}{2}\n"),
                    (4, bcf, "<bcf>warm</bcf>\n"),
                    (5, rxml, "<requests>warm</requests>\n"),
                ] {
                    open_file(&s, Q_OPWR, fid, name, TXP_KIND_TEX);
                    append_file(&s, fid, payload);
                    close_file(&s, fid);
                }

                let saved_fd = (*s.eng).processes[0].fd;
                (*s.eng).processes[0].fd = -1;
                txp_engine_start_finishing(s.eng);
                assert!(!txp_engine_finish_convergence(s.eng));
                (*s.eng).processes[0].fd = saved_fd;

                let e_idx = txp_engine_find_file(s.eng, idx.as_ptr());
                let e_bcf = txp_engine_find_file(s.eng, bcf.as_ptr());
                let e_rxml = txp_engine_find_file(s.eng, rxml.as_ptr());
                assert!((*e_idx).edit_data.is_null());
                assert!((*e_bcf).edit_data.is_null());
                assert!((*e_rxml).edit_data.is_null());

                // Now warm edit updates read custom.dat to DATV2 -> must trigger convergence
                // and stash DATV2 without touching write-only .idx/.bcf/.run.xml.
                open_file(&s, Q_OPWR, 2, dat, TXP_KIND_TEX);
                append_file(&s, 2, "DATV2");
                close_file(&s, 2);
                (*s.eng).processes[0].fd = -1;
                txp_engine_start_finishing(s.eng);
                assert!(txp_engine_finish_convergence(s.eng));
                assert_eq!(
                    std::slice::from_raw_parts((*(*e_dat).edit_data).data, (*(*e_dat).edit_data).len),
                    b"DATV2"
                );
                assert!((*e_idx).edit_data.is_null());
                assert!((*e_bcf).edit_data.is_null());
                assert!((*e_rxml).edit_data.is_null());
                libc::close(saved_fd);
            }
        }
    }
}
