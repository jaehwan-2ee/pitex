// Translated from xetex/common/texlive_provider.c with C2Rust 0.22.1.
extern "C" {
    pub type __sFILEX;
    static mut __stdoutp: *mut FILE;
    static mut __stderrp: *mut FILE;
    fn fclose(_: *mut FILE) -> ::core::ffi::c_int;
    fn fopen(
        __filename: *const ::core::ffi::c_char,
        __mode: *const ::core::ffi::c_char,
    ) -> *mut FILE;
    fn fprintf(_: *mut FILE, _: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    fn fscanf(_: *mut FILE, _: *const ::core::ffi::c_char, ...) -> ::core::ffi::c_int;
    fn fwrite(
        __ptr: *const ::core::ffi::c_void,
        __size: size_t,
        __nitems: size_t,
        __stream: *mut FILE,
    ) -> ::core::ffi::c_ulong;
    fn perror(_: *const ::core::ffi::c_char);
    fn pclose(_: *mut FILE) -> ::core::ffi::c_int;
    fn popen(_: *const ::core::ffi::c_char, _: *const ::core::ffi::c_char) -> *mut FILE;
    fn getline(
        __linep: *mut *mut ::core::ffi::c_char,
        __linecapp: *mut size_t,
        __stream: *mut FILE,
    ) -> ssize_t;
    fn malloc(__size: size_t) -> *mut ::core::ffi::c_void;
    fn calloc(__count: size_t, __size: size_t) -> *mut ::core::ffi::c_void;
    fn free(_: *mut ::core::ffi::c_void);
    fn realloc(__ptr: *mut ::core::ffi::c_void, __size: size_t) -> *mut ::core::ffi::c_void;
    fn abort() -> !;
    fn memmove(
        __dst: *mut ::core::ffi::c_void,
        __src: *const ::core::ffi::c_void,
        __len: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn strcmp(
        __s1: *const ::core::ffi::c_char,
        __s2: *const ::core::ffi::c_char,
    ) -> ::core::ffi::c_int;
    fn strlen(__s: *const ::core::ffi::c_char) -> size_t;
    fn strdup(__s1: *const ::core::ffi::c_char) -> *mut ::core::ffi::c_char;
    fn stat(_: *const ::core::ffi::c_char, _: *mut stat) -> ::core::ffi::c_int;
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
pub type __darwin_uid_t = __uint32_t;
pub type size_t = __darwin_size_t;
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
pub type off_t = __darwin_off_t;
pub type ssize_t = __darwin_ssize_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct table {
    pub hash: C2RustUnnamed_0,
    pub entries: C2RustUnnamed,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed {
    pub buffer: *mut ::core::ffi::c_char,
    pub cap: ::core::ffi::c_int,
    pub len: ::core::ffi::c_int,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct C2RustUnnamed_0 {
    pub pow: ::core::ffi::c_int,
    pub count: ::core::ffi::c_int,
    pub cells: *mut cell,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct cell {
    pub hash: ::core::ffi::c_ulong,
    pub offset: ::core::ffi::c_ulong,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct timespec {
    pub tv_sec: __darwin_time_t,
    pub tv_nsec: ::core::ffi::c_long,
}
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
pub type blksize_t = __darwin_blksize_t;
pub type blkcnt_t = __darwin_blkcnt_t;
pub type dev_t = __darwin_dev_t;
pub type gid_t = __darwin_gid_t;
pub type uid_t = __darwin_uid_t;
pub type nlink_t = __uint16_t;
pub type mode_t = __darwin_mode_t;
pub const __DARWIN_NULL: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<::core::ffi::c_void>();
pub const NULL: *mut ::core::ffi::c_void = __DARWIN_NULL;
pub const LOG: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
unsafe extern "C" fn sdbm_hash(mut p: *const ::core::ffi::c_void) -> ::core::ffi::c_ulong {
    let mut hash: ::core::ffi::c_ulong = 0 as ::core::ffi::c_ulong;
    let mut c: ::core::ffi::c_int = 0;
    let mut str: *const ::core::ffi::c_uchar = p as *const ::core::ffi::c_uchar;
    loop {
        c = *str as ::core::ffi::c_int;
        if !(c != 0) {
            break;
        }
        hash = (c as ::core::ffi::c_ulong)
            .wrapping_add(hash << 6 as ::core::ffi::c_int)
            .wrapping_add(hash << 16 as ::core::ffi::c_int)
            .wrapping_sub(hash);
        str = str.offset(1);
    }
    return hash.wrapping_mul(2654435761 as ::core::ffi::c_ulong);
}
unsafe extern "C" fn init(mut table_0: *mut table) {
    (*table_0).hash.pow = 18 as ::core::ffi::c_int;
    (*table_0).hash.count = 0 as ::core::ffi::c_int;
    (*table_0).hash.cells = calloc(
        ::core::mem::size_of::<cell>() as size_t,
        ((1 as ::core::ffi::c_int) << (*table_0).hash.pow) as size_t,
    ) as *mut cell;
    if (*table_0).hash.cells.is_null() {
        perror(b"calloc for cells\0" as *const u8 as *const ::core::ffi::c_char);
        abort();
    }
    (*table_0).entries.cap = 256 as ::core::ffi::c_int;
    (*table_0).entries.len = 1 as ::core::ffi::c_int;
    (*table_0).entries.buffer = malloc(256 as size_t) as *mut ::core::ffi::c_char;
    if (*table_0).entries.buffer.is_null() {
        perror(b"malloc for entries buffer\0" as *const u8 as *const ::core::ffi::c_char);
        free((*table_0).hash.cells as *mut ::core::ffi::c_void);
        abort();
    }
    *(*table_0)
        .entries
        .buffer
        .offset(0 as ::core::ffi::c_int as isize) = '\0' as i32 as ::core::ffi::c_char;
}
unsafe extern "C" fn lookup(
    mut table_0: *mut table,
    mut key: *const ::core::ffi::c_char,
) -> *mut cell {
    let mut hash: ::core::ffi::c_ulong = sdbm_hash(key as *const ::core::ffi::c_void);
    let mut mask: ::core::ffi::c_ulong = (((1 as ::core::ffi::c_int) << (*table_0).hash.pow)
        - 1 as ::core::ffi::c_int) as ::core::ffi::c_ulong;
    let mut index: ::core::ffi::c_uint = (hash & mask) as ::core::ffi::c_uint;
    let mut cells: *mut cell = (*table_0).hash.cells;
    let mut buffer: *mut ::core::ffi::c_char = (*table_0).entries.buffer;
    while (*cells.offset(index as isize)).offset != 0 as ::core::ffi::c_ulong {
        if (*cells.offset(index as isize)).hash == hash
            && strcmp(
                key,
                buffer.offset((*cells.offset(index as isize)).offset as isize)
                    as *mut ::core::ffi::c_char,
            ) == 0 as ::core::ffi::c_int
        {
            return cells.offset(index as isize) as *mut cell;
        }
        index = (index.wrapping_add(1 as ::core::ffi::c_uint) as ::core::ffi::c_ulong & mask)
            as ::core::ffi::c_uint;
    }
    (*cells.offset(index as isize)).hash = hash;
    return cells.offset(index as isize) as *mut cell;
}
unsafe extern "C" fn grow(mut table_0: *mut table) {
    let mut ocells: *mut cell = (*table_0).hash.cells;
    let mut count: ::core::ffi::c_int = (1 as ::core::ffi::c_int) << (*table_0).hash.pow;
    (*table_0).hash.pow += 1 as ::core::ffi::c_int;
    (*table_0).hash.cells = calloc(
        ::core::mem::size_of::<cell>() as size_t,
        ((1 as ::core::ffi::c_int) << (*table_0).hash.pow) as size_t,
    ) as *mut cell;
    if (*table_0).hash.cells.is_null() {
        perror(b"calloc for growing table\0" as *const u8 as *const ::core::ffi::c_char);
        abort();
    }
    let mut i: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while i < count {
        let mut ocell: *mut cell = ocells.offset(i as isize) as *mut cell;
        if (*ocell).offset != 0 as ::core::ffi::c_ulong {
            let mut ncell: *mut cell = lookup(
                table_0,
                (*table_0).entries.buffer.offset((*ocell).offset as isize)
                    as *mut ::core::ffi::c_char,
            );
            if (*ncell).offset != 0 as ::core::ffi::c_ulong {
                abort();
            }
            *ncell = *ocell;
        }
        i += 1;
    }
    free(ocells as *mut ::core::ffi::c_void);
}
unsafe extern "C" fn find(
    mut table_0: *mut table,
    mut key: *const ::core::ffi::c_char,
) -> *const ::core::ffi::c_char {
    let mut hash: ::core::ffi::c_ulong = sdbm_hash(key as *const ::core::ffi::c_void);
    let mut slots: usize = 1usize << (*table_0).hash.pow;
    let mut mask: ::core::ffi::c_ulong = (slots - 1) as ::core::ffi::c_ulong;
    let mut index: ::core::ffi::c_uint = (hash & mask) as ::core::ffi::c_uint;
    let mut cells: *const cell = (*table_0).hash.cells;
    let mut buffer: *const ::core::ffi::c_char = (*table_0).entries.buffer;
    let mut limit: ::core::ffi::c_ulong = (*table_0).entries.len as ::core::ffi::c_ulong;
    let mut probes: usize = 0;
    while probes < slots && (*cells.offset(index as isize)).offset != 0 as ::core::ffi::c_ulong {
        let mut off: ::core::ffi::c_ulong = (*cells.offset(index as isize)).offset;
        if off < limit
            && (*cells.offset(index as isize)).hash == hash
            && strcmp(key, buffer.offset(off as isize)) == 0 as ::core::ffi::c_int
        {
            let mut p: *const ::core::ffi::c_char = buffer.offset(off as isize);
            while p > buffer
                && *p.offset(-(1 as ::core::ffi::c_int) as isize) as ::core::ffi::c_int != '\0' as i32
            {
                p = p.offset(-1);
            }
            return p;
        }
        index = (index.wrapping_add(1 as ::core::ffi::c_uint) as ::core::ffi::c_ulong & mask)
            as ::core::ffi::c_uint;
        probes += 1;
    }
    return ::core::ptr::null::<::core::ffi::c_char>();
}
/// kpathsea also finds a name with folders: a file whose path ends with it.
unsafe fn find_suffix(
    table_0: *mut table,
    name: *const ::core::ffi::c_char,
) -> *const ::core::ffi::c_char {
    let found = find(table_0, name);
    if !found.is_null() {
        return found;
    }
    let wanted = std::ffi::CStr::from_ptr(name).to_bytes();
    let Some(slash) = wanted.iter().rposition(|b| *b == b'/') else {
        return found;
    };
    if wanted[0] == b'/' || wanted[0] == b'.' {
        return found;
    }
    let path = find(table_0, name.add(slash + 1));
    if path.is_null() {
        return path;
    }
    let bytes = std::ffi::CStr::from_ptr(path).to_bytes();
    if bytes
        .strip_suffix(wanted)
        .is_some_and(|rest| rest.ends_with(b"/"))
    {
        path
    } else {
        ::core::ptr::null()
    }
}
unsafe extern "C" fn has_component(
    mut path: *const ::core::ffi::c_char,
    mut component: *const ::core::ffi::c_char,
) -> bool {
    while *path as ::core::ffi::c_int == *component as ::core::ffi::c_int
        && *component as ::core::ffi::c_int != 0
    {
        path = path.offset(1);
        component = component.offset(1);
    }
    return *component == 0 && (*path == 0 || *path as ::core::ffi::c_int == '/' as i32);
}
unsafe fn rank(
    existing: *const ::core::ffi::c_char,
    root: *const ::core::ffi::c_char,
    dir: *const ::core::ffi::c_char,
) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let path = |raw| std::path::Path::new(std::ffi::OsStr::from_bytes(std::ffi::CStr::from_ptr(raw).to_bytes()));
    let existing = path(existing);
    let Some(name) = existing.file_name() else { return false };
    let candidate = path(root).join(path(dir)).join(name);
    (*(&raw const user_trees)).as_ref().is_some_and(|trees| trees.precedes(&candidate, existing))
}
unsafe extern "C" fn add(
    mut table_0: *mut table,
    mut root: *const ::core::ffi::c_char,
    mut dir: *const ::core::ffi::c_char,
    mut name: *const ::core::ffi::c_char,
) {
    let mut has_dot: bool = 0 as ::core::ffi::c_int != 0;
    let mut p: *const ::core::ffi::c_char = name;
    while *p != 0 {
        if *p as ::core::ffi::c_int == '.' as i32 {
            has_dot = 1 as ::core::ffi::c_int != 0;
            break;
        } else {
            p = p.offset(1);
        }
    }
    if !has_dot {
        return;
    }
    if has_component(dir, b"doc\0" as *const u8 as *const ::core::ffi::c_char) as ::core::ffi::c_int
        != 0
        || has_component(dir, b"source\0" as *const u8 as *const ::core::ffi::c_char)
            as ::core::ffi::c_int
            != 0
    {
        return;
    }
    let mut c: *mut cell = lookup(table_0, name);
    if (*c).offset != 0 as ::core::ffi::c_ulong {
        let mut p_0: *mut ::core::ffi::c_char =
            (*table_0).entries.buffer.offset((*c).offset as isize) as *mut ::core::ffi::c_char;
        while *p_0.offset(-(1 as ::core::ffi::c_int) as isize) != 0 {
            p_0 = p_0.offset(-(1 as ::core::ffi::c_int as isize));
        }
        if rank(p_0, root, dir) {
            fprintf(
                __stderrp,
                b"add: %s/%s/%s shadows previous binding\n  (already having: %s)\n\0" as *const u8
                    as *const ::core::ffi::c_char,
                root,
                dir,
                name,
                p_0,
            );
        } else {
            return;
        }
    } else {
        (*table_0).hash.count += 1 as ::core::ffi::c_int;
    }
    let mut rlen: ::core::ffi::c_int = strlen(root) as ::core::ffi::c_int;
    let mut dlen: ::core::ffi::c_int = strlen(dir) as ::core::ffi::c_int;
    let mut nlen: ::core::ffi::c_int = strlen(name) as ::core::ffi::c_int;
    let mut tlen: ::core::ffi::c_int = (*table_0).entries.len
        + rlen
        + 1 as ::core::ffi::c_int
        + dlen
        + 1 as ::core::ffi::c_int
        + nlen
        + 1 as ::core::ffi::c_int;
    if (*table_0).entries.cap < tlen {
        while (*table_0).entries.cap < tlen {
            (*table_0).entries.cap *= 2 as ::core::ffi::c_int;
        }
        (*table_0).entries.buffer = realloc(
            (*table_0).entries.buffer as *mut ::core::ffi::c_void,
            (*table_0).entries.cap as size_t,
        ) as *mut ::core::ffi::c_char;
        if (*table_0).entries.buffer.is_null() {
            perror(b"realloc for growing buffer\0" as *const u8 as *const ::core::ffi::c_char);
            abort();
        }
    }
    let mut data: *mut ::core::ffi::c_char = (*table_0)
        .entries
        .buffer
        .offset((*table_0).entries.len as isize);
    memmove(
        data as *mut ::core::ffi::c_void,
        root as *const ::core::ffi::c_void,
        rlen as size_t,
    );
    data = data.offset(rlen as isize);
    let fresh0 = data;
    data = data.offset(1);
    *fresh0 = '/' as i32 as ::core::ffi::c_char;
    memmove(
        data as *mut ::core::ffi::c_void,
        dir as *const ::core::ffi::c_void,
        dlen as size_t,
    );
    data = data.offset(dlen as isize);
    let fresh1 = data;
    data = data.offset(1);
    *fresh1 = '/' as i32 as ::core::ffi::c_char;
    memmove(
        data as *mut ::core::ffi::c_void,
        name as *const ::core::ffi::c_void,
        nlen as size_t,
    );
    *data.offset(nlen as isize) = 0 as ::core::ffi::c_char;
    (*c).offset =
        data.offset_from((*table_0).entries.buffer) as ::core::ffi::c_long as ::core::ffi::c_ulong;
    (*table_0).entries.len = tlen;
    if (*table_0).hash.count * 3 as ::core::ffi::c_int
        == ((1 as ::core::ffi::c_int) << (*table_0).hash.pow) * 2 as ::core::ffi::c_int
    {
        grow(table_0);
    }
}
unsafe extern "C" fn process_line(mut table_0: *mut table, mut path: *mut ::core::ffi::c_char) {
    let mut f: *mut FILE =
        fopen(path, b"rb\0" as *const u8 as *const ::core::ffi::c_char) as *mut FILE;
    if f.is_null() {
        perror(b"Cannot open file\0" as *const u8 as *const ::core::ffi::c_char);
        fprintf(
            __stderrp,
            b"File: %s\n\0" as *const u8 as *const ::core::ffi::c_char,
            path,
        );
        return;
    }
    let mut slash: *mut ::core::ffi::c_char = ::core::ptr::null_mut::<::core::ffi::c_char>();
    let mut p: *mut ::core::ffi::c_char = path;
    while *p != 0 {
        if *p as ::core::ffi::c_int == '/' as i32 {
            slash = p;
        }
        p = p.offset(1);
    }
    if !slash.is_null() {
        *slash = 0 as ::core::ffi::c_char;
    }
    let mut sub: *mut ::core::ffi::c_char = ::core::ptr::null_mut::<::core::ffi::c_char>();
    let mut line: *mut ::core::ffi::c_char = ::core::ptr::null_mut::<::core::ffi::c_char>();
    let mut cap: size_t = 0 as size_t;
    let mut len: ssize_t = 0;
    loop {
        len = getline(&raw mut line, &raw mut cap, f);
        if !(len != -(1 as ::core::ffi::c_int) as ssize_t) {
            break;
        }
        if len == 0 as ssize_t {
            continue;
        }
        if *line.offset((len - 1 as ssize_t) as isize) as ::core::ffi::c_int == '\n' as i32 {
            *line.offset((len - 1 as ssize_t) as isize) = '\0' as i32 as ::core::ffi::c_char;
            len -= 1;
        }
        if len == 0 as ssize_t {
            continue;
        }
        if *line.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_int == '.' as i32
            && *line.offset((len - 1 as ssize_t) as isize) as ::core::ffi::c_int == ':' as i32
        {
            if *line.offset((len - 2 as ssize_t) as isize) as ::core::ffi::c_int == '/' as i32 {
                *line.offset((len - 2 as ssize_t) as isize) = 0 as ::core::ffi::c_char;
            } else {
                *line.offset((len - 1 as ssize_t) as isize) = 0 as ::core::ffi::c_char;
            }
            free(sub as *mut ::core::ffi::c_void);
            sub = strdup(
                if *line.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_int
                    == '/' as i32
                {
                    line.offset(2 as ::core::ffi::c_int as isize)
                } else {
                    line.offset(1 as ::core::ffi::c_int as isize)
                },
            );
            if sub.is_null() {
                perror(b"strdup\0" as *const u8 as *const ::core::ffi::c_char);
                free(line as *mut ::core::ffi::c_void);
                fclose(f);
                return;
            }
        } else {
            add(
                table_0,
                path,
                if !sub.is_null() {
                    sub as *const ::core::ffi::c_char
                } else {
                    b"\0" as *const u8 as *const ::core::ffi::c_char
                },
                line,
            );
        }
    }
    free(sub as *mut ::core::ffi::c_void);
    free(line as *mut ::core::ffi::c_void);
    if fclose(f) != 0 as ::core::ffi::c_int {
        perror(b"fclose\0" as *const u8 as *const ::core::ffi::c_char);
    }
}
#[no_mangle]
pub static mut table: table = table {
    hash: C2RustUnnamed_0 {
        pow: 0,
        count: 0,
        cells: ::core::ptr::null::<cell>() as *mut cell,
    },
    entries: C2RustUnnamed {
        buffer: ::core::ptr::null::<::core::ffi::c_char>() as *mut ::core::ffi::c_char,
        cap: 0,
        len: 0,
    },
};
const LS_R_ENV: &str = "PITEX_PREVIEW_LS_R";
const SEARCH_ENV: &str = "PITEX_PREVIEW_SEARCH";
const CACHE_ENV: &str = "PITEX_PREVIEW_CACHE";
const _: () = assert!(
    ::core::mem::size_of::<cell>() == 16 && ::core::mem::align_of::<cell>() == 8
);
unsafe fn install_mapped(mapped: pitex_preview_engine::lsr_cache::MappedLsrCache) {
    table.hash.pow = mapped.pow;
    table.hash.count = mapped.count;
    table.hash.cells = mapped.cells_ptr as *mut cell;
    table.entries.buffer = mapped.entries_ptr as *mut ::core::ffi::c_char;
    table.entries.len = mapped.entries_len;
    table.entries.cap = mapped.entries_len;
    if std::env::var_os(LS_R_ENV).is_none() && !mapped.lsr_env.is_empty() {
        std::env::set_var(
            LS_R_ENV,
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&mapped.lsr_env),
        );
    }
    if std::env::var_os(SEARCH_ENV).is_none() && !mapped.search.is_empty() {
        std::env::set_var(
            SEARCH_ENV,
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&mapped.search),
        );
    }
    user_trees = Some(pitex_preview_engine::lsr_cache::UserTrees::read(&mapped.search));
    std::mem::forget(mapped);
}
/// 0 before the file lists are read, 1 when they are usable, -1 without a TeX Live.
static mut loaded: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
static mut user_trees: Option<pitex_preview_engine::lsr_cache::UserTrees> = None;
static mut lsr_stamps: Option<Vec<Option<pitex_preview_engine::lsr_cache::FileStamp>>> = None;

fn lsr_paths() -> Vec<u8> {
    std::env::var_os(LS_R_ENV)
        .map(std::os::unix::ffi::OsStringExt::into_vec)
        .unwrap_or_default()
}
fn current_lsr_stamps() -> Vec<Option<pitex_preview_engine::lsr_cache::FileStamp>> {
    lsr_paths()
        .split(|&c| c == b'\n')
        .filter(|path| !path.is_empty())
        .map(pitex_preview_engine::lsr_cache::stamp_path)
        .collect()
}
/// A file in the user's TEXMF trees or a TEXINPUTS entry, which have no `ls-R`.
pub unsafe fn texlive_user_file(name: &std::ffi::CStr, extension: Option<&str>) -> Option<std::ffi::CString> {
    if !list_texlive_files() {
        return None;
    }
    let trees = (*(&raw const user_trees)).as_ref()?;
    let found = trees.find(name.to_bytes(), extension, || {
        let path = find(&raw mut table, name.as_ptr());
        (!path.is_null()).then(|| {
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(std::ffi::CStr::from_ptr(path).to_bytes()).into()
        })
    })?;
    std::ffi::CString::new(std::os::unix::ffi::OsStringExt::into_vec(found.into_os_string())).ok()
}
/// A file in TEXINPUTS / format path segments that precede `.` (CWD).
pub unsafe fn texlive_user_file_before_cwd(name: &std::ffi::CStr, extension: Option<&str>) -> Option<std::ffi::CString> {
    if !list_texlive_files() {
        return None;
    }
    let trees = (*(&raw const user_trees)).as_ref()?;
    let found = trees.find_before_cwd(name.to_bytes(), extension, || {
        let path = find(&raw mut table, name.as_ptr());
        (!path.is_null()).then(|| {
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(std::ffi::CStr::from_ptr(path).to_bytes()).into()
        })
    })?;
    std::ffi::CString::new(std::os::unix::ffi::OsStringExt::into_vec(found.into_os_string())).ok()
}
/// The project file that kpathsea opens for `name` when only one in another letter case is there.
pub unsafe fn texlive_other_case(name: &std::ffi::CStr) -> Option<std::ffi::CString> {
    if !list_texlive_files() {
        return None;
    }
    let found = (*(&raw const user_trees)).as_ref()?.other_case(name.to_bytes())?;
    std::ffi::CString::new(std::os::unix::ffi::OsStringExt::into_vec(found.into_os_string())).ok()
}
/// Whether the search path for `name` includes the working folder.
pub unsafe fn texlive_searches_cwd(name: &str) -> bool {
    !list_texlive_files()
        || (*(&raw const user_trees)).as_ref().is_none_or(|trees| trees.searches_cwd(name.as_bytes()))
}
/// The path of `name` in any TeX tree, in kpathsea's order.
pub unsafe fn texlive_search(name: &std::ffi::CStr) -> Option<std::ffi::CString> {
    texlive_user_file(name, None).or_else(|| {
        let path = texlive_file_path(name.as_ptr(), ::core::ptr::null_mut::<FILE>());
        (!path.is_null()).then(|| std::ffi::CStr::from_ptr(path).to_owned())
    })
}
/// The path of `name` searched under `TEXINPUTS` (for TeX-format files like `.cmap`/`.enc`).
pub unsafe fn texlive_search_tex(name: &std::ffi::CStr) -> Option<std::ffi::CString> {
    texlive_user_file(name, Some("tex")).or_else(|| {
        let path = texlive_file_path_for_format(name.as_ptr(), ::core::ptr::null_mut::<FILE>(), 26);
        (!path.is_null()).then(|| std::ffi::CStr::from_ptr(path).to_owned())
    })
}
/// Reads the file lists again after an installation. True when a system tree
/// changed, so a running engine process has an outdated list.
pub unsafe fn texlive_refresh() -> bool {
    if loaded != 1 as ::core::ffi::c_int {
        return false;
    }
    if let Some(trees) = (*(&raw mut user_trees)).as_mut() {
        trees.refresh();
    }
    let stamps = current_lsr_stamps();
    let known = (*(&raw mut lsr_stamps)).get_or_insert_with(|| stamps.clone());
    // A missing list is being replaced; the next update sees the new one.
    if *known == stamps || stamps.contains(&None) {
        return false;
    }
    // The previous table stays allocated: an installation is rare.
    let previous = table;
    let previous_trees = (*(&raw mut user_trees)).take();
    let list = lsr_paths();
    let previous_search = std::env::var_os(SEARCH_ENV);
    std::env::remove_var(LS_R_ENV);
    std::env::remove_var(SEARCH_ENV);
    loaded = 0 as ::core::ffi::c_int;
    if !list_texlive_files() {
        table = previous;
        user_trees = previous_trees;
        loaded = 1 as ::core::ffi::c_int;
        std::env::set_var(LS_R_ENV, <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&list));
        if let Some(search) = previous_search {
            std::env::set_var(SEARCH_ENV, search);
        }
        return false;
    }
    // The new list can name other trees.
    lsr_stamps = Some(current_lsr_stamps());
    true
}
unsafe extern "C" fn list_texlive_files() -> bool {
    if loaded != 0 {
        return loaded == 1 as ::core::ffi::c_int;
    }
    loaded = -(1 as ::core::ffi::c_int);
    let cache_dir = std::env::var_os(CACHE_ENV)
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let env_list = std::env::var_os(LS_R_ENV);
    let env_search = std::env::var_os(SEARCH_ENV).filter(|v| !v.is_empty());
    if let Some(ref dir) = cache_dir {
        let expected = env_list
            .as_deref()
            .map(std::os::unix::ffi::OsStrExt::as_bytes);
        if let Some(mapped) = pitex_preview_engine::lsr_cache::try_load(dir, expected) {
            install_mapped(mapped);
            loaded = 1 as ::core::ffi::c_int;
            return true;
        }
    }
    init(&raw mut table);
    let mut line: *mut ::core::ffi::c_char = ::core::ptr::null_mut::<::core::ffi::c_char>();
    let mut cap: size_t = 0 as size_t;
    let mut len: ssize_t = 0;
    let mut ret: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    let mut lsr_inputs: Vec<(Vec<u8>, pitex_preview_engine::lsr_cache::FileStamp)> = Vec::new();
    let mut can_cache: bool = true;
    // The driver exports the ls-R list it found, so the engine it starts skips
    // a second kpsewhich run (about 0.1 s) per process launch.
    if let (Some(list), Some(search)) = (env_list, env_search) {
        user_trees = Some(pitex_preview_engine::lsr_cache::UserTrees::read(
            std::os::unix::ffi::OsStrExt::as_bytes(search.as_os_str()),
        ));
        for path in std::os::unix::ffi::OsStrExt::as_bytes(list.as_os_str()).split(|&c| c == b'\n') {
            if let Ok(cpath) = std::ffi::CString::new(path) {
                if !cpath.as_bytes().is_empty() {
                    process_line(&raw mut table, cpath.into_raw());
                }
            }
        }
        loaded = 1 as ::core::ffi::c_int;
        return true;
    }
    let mut found: Vec<u8> = Vec::new();
    let mut search: Option<Vec<u8>> = None;
    let command = pitex_preview_engine::lsr_cache::index_command();
    let mut p: *mut FILE = popen(
        command.as_ptr(),
        b"r\0" as *const u8 as *const ::core::ffi::c_char,
    );
    if p.is_null() {
        perror(b"popen\0" as *const u8 as *const ::core::ffi::c_char);
        return 0 as ::core::ffi::c_int != 0;
    }
    loop {
        len = getline(&raw mut line, &raw mut cap, p);
        if !(len != -(1 as ::core::ffi::c_int) as ssize_t) {
            break;
        }
        if len > 0 as ssize_t
            && *line.offset((len - 1 as ssize_t) as isize) as ::core::ffi::c_int == '\n' as i32
        {
            *line.offset((len - 1 as ssize_t) as isize) = '\0' as i32 as ::core::ffi::c_char;
        }
        if len == 0 as ssize_t {
            continue;
        }
        let path_bytes = std::ffi::CStr::from_ptr(line).to_bytes();
        if search.is_none() {
            let Some(expanded) = pitex_preview_engine::lsr_cache::expand_defaults(path_bytes) else {
                free(line as *mut ::core::ffi::c_void);
                pclose(p);
                return false;
            };
            user_trees = Some(pitex_preview_engine::lsr_cache::UserTrees::read(&expanded));
            search = Some(expanded);
        } else if !path_bytes.is_empty() {
            if can_cache {
                if let Some(stamp) = pitex_preview_engine::lsr_cache::stamp_path(path_bytes) {
                    lsr_inputs.push((path_bytes.to_vec(), stamp));
                } else {
                    can_cache = false;
                }
            }
            found.extend_from_slice(path_bytes);
            found.push(b'\n');
            process_line(&raw mut table, line);
        }
    }
    free(line as *mut ::core::ffi::c_void);
    ret = pclose(p);
    if ret == -(1 as ::core::ffi::c_int) {
        perror(b"pclose\0" as *const u8 as *const ::core::ffi::c_char);
    } else if ret > 0 as ::core::ffi::c_int {
        fprintf(
            __stderrp,
            b"Exit code: %d\n\0" as *const u8 as *const ::core::ffi::c_char,
            ret,
        );
    } else {
        let Some(search) = search else { return false };
        loaded = 1 as ::core::ffi::c_int;
        std::env::set_var(LS_R_ENV, <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&found));
        std::env::set_var(SEARCH_ENV, <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&search));
        if can_cache {
            if let Some(ref dir) = cache_dir {
                let cells = std::slice::from_raw_parts(
                    table.hash.cells as *const u8,
                    (1usize << table.hash.pow) * ::core::mem::size_of::<cell>(),
                );
                let entries = std::slice::from_raw_parts(
                    table.entries.buffer as *const u8,
                    table.entries.len as usize,
                );
                if pitex_preview_engine::lsr_cache::save(
                    dir,
                    &lsr_inputs,
                    &search,
                    table.hash.pow,
                    table.hash.count,
                    cells,
                    entries,
                ) {
                    if let Some(mapped) = pitex_preview_engine::lsr_cache::try_load(dir, Some(&found)) {
                        free(table.hash.cells as *mut ::core::ffi::c_void);
                        free(table.entries.buffer as *mut ::core::ffi::c_void);
                        install_mapped(mapped);
                    }
                }
            }
        }
    }
    return loaded == 1 as ::core::ffi::c_int;
}
#[cfg(test)]
#[path = "../../../shared/lsr_cache_tests.rs"]
mod lsr_cache_tests;
unsafe extern "C" fn stat_path(
    mut path: *const ::core::ffi::c_char,
    mut size: *mut ::core::ffi::c_int,
    mut mtime: *mut ::core::ffi::c_int,
) {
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
    if !path.is_null() && stat(path, &raw mut st) == 0 as ::core::ffi::c_int {
        *size = st.st_size as ::core::ffi::c_int;
        *mtime = st.st_mtimespec.tv_sec as ::core::ffi::c_int;
    } else {
        *size = -(1 as ::core::ffi::c_int);
        *mtime = -(1 as ::core::ffi::c_int);
    };
}
fn format_for_ttbc(format: ::core::ffi::c_uint) -> Option<&'static str> {
    match format {
        1 => Some("pk"),
        3 => Some("tfm"),
        4 => Some("afm"),
        6 => Some("bib"),
        7 => Some("bst"),
        11 => Some("map"),
        20 => Some("ofm"),
        23 => Some("ovf"),
        25 | 26 | 59 => Some("tex"),
        30 => Some("pro"),
        32 => Some("pfb"),
        33 => Some("vf"),
        36 => Some("ttf"),
        44 => Some("enc"),
        45 => Some("cmap"),
        46 => Some("sfd"),
        47 => Some("otf"),
        _ => None,
    }
}
#[no_mangle]
pub unsafe extern "C" fn texlive_file_path_for_format(
    mut name: *const ::core::ffi::c_char,
    mut record_dependency: *mut FILE,
    mut format: ::core::ffi::c_uint,
) -> *const ::core::ffi::c_char {
    if !list_texlive_files() {
        fprintf(
            __stderrp,
            b"TeXlive is not available\n\0" as *const u8 as *const ::core::ffi::c_char,
        );
        return ::core::ptr::null::<::core::ffi::c_char>();
    }
    let mut path: *const ::core::ffi::c_char = find_suffix(&raw mut table, name);
    // Building the format reads installation files before the document
    // search begins. A restricted TEXINPUTS applies to the document itself.
    if record_dependency.is_null() && !path.is_null() {
        if let Some(trees) = (*(&raw const user_trees)).as_ref() {
            use std::os::unix::ffi::OsStrExt;
            let file = std::ffi::OsStr::from_bytes(std::ffi::CStr::from_ptr(path).to_bytes());
            if !trees.accepts_indexed(std::path::Path::new(file), format_for_ttbc(format)) {
                return ::core::ptr::null();
            }
        }
    }
    if !record_dependency.is_null() {
        let mut size: ::core::ffi::c_int = 0;
        let mut mtime: ::core::ffi::c_int = 0;
        stat_path(path, &raw mut size, &raw mut mtime);
        fprintf(
            record_dependency,
            b"%s\n%d:%d\n\0" as *const u8 as *const ::core::ffi::c_char,
            name,
            size,
            mtime,
        );
    }
    return path;
}
#[no_mangle]
pub unsafe extern "C" fn texlive_file_path(
    mut name: *const ::core::ffi::c_char,
    mut record_dependency: *mut FILE,
) -> *const ::core::ffi::c_char {
    return texlive_file_path_for_format(name, record_dependency, 0 as ::core::ffi::c_uint);
}
#[no_mangle]
pub unsafe extern "C" fn texlive_check_dependencies(mut record: *mut FILE) -> bool {
    let mut name: [::core::ffi::c_char; 1024] = [0; 1024];
    let mut size: ::core::ffi::c_int = 0;
    let mut mtime: ::core::ffi::c_int = 0;
    while fscanf(
        record,
        b"%1023[^\n]\n%d:%d\n\0" as *const u8 as *const ::core::ffi::c_char,
        &raw mut name as *mut ::core::ffi::c_char,
        &raw mut size,
        &raw mut mtime,
    ) == 3 as ::core::ffi::c_int
    {
        let mut size2: ::core::ffi::c_int = 0;
        let mut mtime2: ::core::ffi::c_int = 0;
        stat_path(
            find_suffix(&raw mut table, &raw mut name as *mut ::core::ffi::c_char),
            &raw mut size2,
            &raw mut mtime2,
        );
        if size != size2 || mtime != mtime2 {
            return 0 as ::core::ffi::c_int != 0;
        }
    }
    return 1 as ::core::ffi::c_int != 0;
}
#[no_mangle]
pub unsafe extern "C" fn texlive_available() -> bool {
    return list_texlive_files() as ::core::ffi::c_int == 1 as ::core::ffi::c_int;
}
