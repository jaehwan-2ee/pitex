/* Pitex embedded preview engine — reference-counted byte buffer.
 * Pitex-authored (AGPL-3.0-or-later). */
// Translated from driver/tbuf.c with C2Rust 0.22.1.
extern "C" {
    fn malloc(__size: size_t) -> *mut ::core::ffi::c_void;
    fn calloc(__count: size_t, __size: size_t) -> *mut ::core::ffi::c_void;
    fn free(_: *mut ::core::ffi::c_void);
    fn realloc(__ptr: *mut ::core::ffi::c_void, __size: size_t) -> *mut ::core::ffi::c_void;
    fn abort() -> !;
    fn memcpy(
        __dst: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __n: size_t,
    ) -> *mut ::core::ffi::c_void;
}
pub type __darwin_size_t = usize;
pub type size_t = __darwin_size_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct tbuf {
    pub data: *mut ::core::ffi::c_uchar,
    pub len: size_t,
    pub cap: size_t,
    pub refs: ::core::ffi::c_int,
}
pub const __DARWIN_NULL: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<::core::ffi::c_void>();
pub const NULL: *mut ::core::ffi::c_void = __DARWIN_NULL;
#[no_mangle]
pub unsafe extern "C" fn tbuf_new(mut cap: size_t) -> *mut tbuf {
    let mut b: *mut tbuf =
        calloc(1 as size_t, ::core::mem::size_of::<tbuf>() as size_t) as *mut tbuf;
    if b.is_null() {
        abort();
    }
    (*b).cap = if cap != 0 { cap } else { 16 as size_t };
    (*b).data = malloc((*b).cap) as *mut ::core::ffi::c_uchar;
    if (*b).data.is_null() {
        abort();
    }
    (*b).refs = 1 as ::core::ffi::c_int;
    return b;
}
#[no_mangle]
pub unsafe extern "C" fn tbuf_from_copy(
    mut data: *const ::core::ffi::c_void,
    mut len: size_t,
) -> *mut tbuf {
    let mut b: *mut tbuf = tbuf_new(len.wrapping_add(1 as size_t));
    if len != 0 {
        memcpy((*b).data as *mut ::core::ffi::c_void, data, len);
    }
    (*b).len = len;
    return b;
}
#[no_mangle]
pub unsafe extern "C" fn tbuf_read_file(mut path: *const ::core::ffi::c_char) -> *mut tbuf {
    if path.is_null() {
        return ::core::ptr::null_mut::<tbuf>();
    }
    use std::ffi::OsStr;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let Ok(file) = std::fs::File::open(OsStr::from_bytes(
        std::ffi::CStr::from_ptr(path).to_bytes(),
    )) else {
        return ::core::ptr::null_mut::<tbuf>();
    };
    let mut initial_cap: size_t = 4096;
    if let Ok(meta) = file.metadata() {
        if meta.is_file() {
            let sz = meta.len();
            if sz > 0 && sz <= (512 * 1024 * 1024) as u64 {
                initial_cap = sz as size_t;
            }
        }
    }
    let fd = file.as_raw_fd();
    let mut b: *mut tbuf = tbuf_new(initial_cap);
    loop {
        if (*b).len == (*b).cap {
            let mut probe: u8 = 0;
            let r = libc::read(fd, (&raw mut probe).cast(), 1);
            if r == 0 {
                break;
            }
            if r < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                tbuf_drop(b);
                return ::core::ptr::null_mut::<tbuf>();
            }
            let Some(new_cap) = (*b).cap.checked_mul(2).filter(|&c| c <= isize::MAX as usize) else {
                tbuf_drop(b);
                return ::core::ptr::null_mut::<tbuf>();
            };
            (*b).cap = new_cap.max(16);
            (*b).data = realloc((*b).data as *mut ::core::ffi::c_void, (*b).cap)
                as *mut ::core::ffi::c_uchar;
            if (*b).data.is_null() {
                abort();
            }
            *(*b).data.add((*b).len) = probe;
            (*b).len = (*b).len.wrapping_add(1);
            continue;
        }
        let avail = (*b).cap.wrapping_sub((*b).len);
        let r = libc::read(fd, (*b).data.add((*b).len).cast(), avail);
        if r == 0 {
            break;
        }
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            tbuf_drop(b);
            return ::core::ptr::null_mut::<tbuf>();
        }
        (*b).len = (*b).len.wrapping_add(r as size_t);
    }
    return b;
}
#[no_mangle]
pub unsafe extern "C" fn tbuf_keep(mut b: *mut tbuf) -> *mut tbuf {
    if !b.is_null() {
        (*b).refs += 1;
    }
    return b;
}
#[no_mangle]
pub unsafe extern "C" fn tbuf_drop(mut b: *mut tbuf) {
    if b.is_null() || {
        (*b).refs -= 1;
        (*b).refs > 0 as ::core::ffi::c_int
    } {
        return;
    }
    free((*b).data as *mut ::core::ffi::c_void);
    free(b as *mut ::core::ffi::c_void);
}
#[no_mangle]
pub unsafe extern "C" fn tbuf_append(
    mut b: *mut tbuf,
    mut data: *const ::core::ffi::c_void,
    mut len: size_t,
) {
    if (*b).len.wrapping_add(len) > (*b).cap {
        let mut cap: size_t = (*b).cap;
        while cap < (*b).len.wrapping_add(len) {
            cap = cap.wrapping_mul(2 as size_t);
        }
        (*b).data =
            realloc((*b).data as *mut ::core::ffi::c_void, cap) as *mut ::core::ffi::c_uchar;
        if (*b).data.is_null() {
            abort();
        }
        (*b).cap = cap;
    }
    memcpy(
        (*b).data.offset((*b).len as isize) as *mut ::core::ffi::c_void,
        data,
        len,
    );
    (*b).len = (*b).len.wrapping_add(len);
}
