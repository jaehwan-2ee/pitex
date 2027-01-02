/* Pitex embedded preview engine — raster images to PDF image XObjects.
 * Independently written from the PNG, JPEG/JFIF and BMP specifications.
 * Pitex-authored (AGPL-3.0-or-later). */
// Translated from driver/images.c with C2Rust 0.22.1.
#[path = "../../shared/png_highcolor.rs"]
mod png_highcolor;
static mut IMAGE_APPLY_GAMMA: i32 = 0;
static mut IMAGE_TARGET_GAMMA: i32 = 1000;
static mut IMAGE_ASSUMED_GAMMA: i32 = 2200;
static mut IMAGE_HIGHCOLOR: i32 = 1;
static mut IMAGE_RESOLUTION: i32 = 72;
#[no_mangle]
pub unsafe extern "C" fn pitex_image_configuration(apply:i32,target:i32,assumed:i32,high:i32,resolution:i32) {
    IMAGE_APPLY_GAMMA=apply;IMAGE_TARGET_GAMMA=target;IMAGE_ASSUMED_GAMMA=assumed;IMAGE_HIGHCOLOR=high;IMAGE_RESOLUTION=resolution;crate::shared_imginfo::pitex_img_info_resolution(resolution);
}
unsafe fn png_gamma(data:&[u8])->f64 {
    if IMAGE_APPLY_GAMMA==0{return 1.}
    let mut gamma=IMAGE_ASSUMED_GAMMA.max(1) as f64/1000.;let mut at=8usize;
    while at+12<=data.len(){let n=u32::from_be_bytes(data[at..at+4].try_into().unwrap()) as usize;
        let Some(body)=data.get(at+8..at+8+n)else{break};
        if &data[at+4..at+8]==b"gAMA"&&body.len()==4{let file=u32::from_be_bytes(body.try_into().unwrap()) as f64/100000.;if file>0.{gamma=1./file;}}
        if &data[at+4..at+8]==b"sRGB"{gamma=2.2;}
        at+=n+12;
    }gamma/(IMAGE_TARGET_GAMMA.max(1) as f64/1000.)
}
unsafe fn zlib_crc32(bytes: &[u8]) -> u32 {
    let mut c: ::core::ffi::c_ulong = 0;
    for chunk in bytes.chunks(1 << 24) {
        c = crc32(c, chunk.as_ptr(), chunk.len() as ::core::ffi::c_uint);
    }
    c as u32
}
fn icc_profile_matches(profile: &[u8], expected_channels: i32) -> bool {
    if profile.len() < 128 || &profile[36..40] != b"acsp" || profile[8] > 4 {
        return false;
    }
    match expected_channels {
        1 => &profile[16..20] == b"GRAY",
        3 => &profile[16..20] == b"RGB ",
        4 => &profile[16..20] == b"CMYK",
        _ => false,
    }
}
unsafe fn inflate_png_iccp(chunk_data: &[u8]) -> Option<Vec<u8>> {
    let nul = chunk_data.iter().position(|&b| b == 0)?;
    if nul == 0 || nul > 79 || nul + 2 >= chunk_data.len() || chunk_data[nul + 1] != 0 {
        return None;
    }
    let compressed = &chunk_data[nul + 2..];
    let mut raw: pbuf = pbuf {
        data: ::core::ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    let ok =
        pbuf_inflate(&raw mut raw, compressed.as_ptr(), compressed.len()) == 0 && raw.len >= 128;
    let out = if ok {
        Some(std::slice::from_raw_parts(raw.data, raw.len).to_vec())
    } else {
        None
    };
    pbuf_free(&raw mut raw);
    out
}
fn xetex_png_gamma(gama_val: u32, has_icc: bool, has_srgb: bool) -> f64 {
    if has_icc || has_srgb || gama_val == 0 {
        return 1.0;
    }
    let file_gamma = gama_val as f64 / 100000.0;
    if file_gamma <= 0.0 {
        return 1.0;
    }
    let exp = 1.0 / (file_gamma * 2.2);
    if (exp - 1.0).abs() > 1e-3 { exp } else { 1.0 }
}
const IMG_CACHE_MAGIC: &[u8; 8] = b"PIMG0001";
const IMG_CACHE_MAX_FILES: usize = 256;
const IMG_CACHE_MAX_BYTES: u64 = 256 << 20;
fn img_cache_dir() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("PITEX_PREVIEW_CACHE")?;
    if root.is_empty() {
        return None;
    }
    Some(std::path::PathBuf::from(root).join("imgcache"))
}
unsafe fn img_cache_path(
    data: &[u8],
    name: *const ::core::ffi::c_char,
    pdftex: bool,
) -> Option<std::path::PathBuf> {
    let dir = img_cache_dir()?;
    let mut identity = String::new();
    if !name.is_null() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(
            std::ffi::CStr::from_ptr(name).to_bytes(),
        ));
        if let Ok(canon) = std::fs::canonicalize(path) {
            if let Ok(meta) = std::fs::metadata(&canon) {
                if meta.len() == data.len() as u64 {
                    identity = format!(
                        "{}:{}:{}:{}",
                        canon.to_string_lossy(),
                        meta.len(),
                        meta.mtime(),
                        meta.mtime_nsec(),
                    );
                }
            }
        }
    }
    let crc = zlib_crc32(data);
    let key_input = format!(
        "v1|{}|{}|{:08x}|{}|{}|{}|{}|{}",
        identity,
        data.len(),
        crc,
        IMAGE_APPLY_GAMMA,
        IMAGE_TARGET_GAMMA,
        IMAGE_ASSUMED_GAMMA,
        IMAGE_HIGHCOLOR,
        pdftex as u8
    );
    let key = crate::embedded_aux::md5(key_input.as_bytes());
    Some(dir.join(format!("{key}.pimg")))
}
unsafe fn img_cache_load(path: &std::path::Path, img: *mut pdf_image) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    const HDR: usize = 8 + 4 + 4 + 4 + 4 + 8 + 8 + 8;
    if bytes.len() < HDR || &bytes[0..8] != IMG_CACHE_MAGIC {
        let _ = std::fs::remove_file(path);
        return false;
    }
    let width = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let height = i32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let icc_n = i32::from_le_bytes(bytes[16..20].try_into().unwrap());
    let dict_len = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
    let data_len = u64::from_le_bytes(bytes[24..32].try_into().unwrap()) as usize;
    let smask_len = u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
    let icc_len = u64::from_le_bytes(bytes[40..48].try_into().unwrap()) as usize;
    let total = HDR
        .checked_add(dict_len)
        .and_then(|n| n.checked_add(data_len))
        .and_then(|n| n.checked_add(smask_len))
        .and_then(|n| n.checked_add(icc_len));
    if width <= 0 || height <= 0 || dict_len >= 192 || total != Some(bytes.len()) {
        let _ = std::fs::remove_file(path);
        return false;
    }
    let mut off = HDR;
    let dict_slice = &bytes[off..off + dict_len];
    if dict_slice.contains(&0) {
        let _ = std::fs::remove_file(path);
        return false;
    }
    off += dict_len;
    let data_slice = &bytes[off..off + data_len];
    off += data_len;
    let smask_slice = &bytes[off..off + smask_len];
    off += smask_len;
    let icc_slice = &bytes[off..off + icc_len];
    pbuf_free(&raw mut (*img).data);
    pbuf_free(&raw mut (*img).smask);
    pbuf_free(&raw mut (*img).icc);
    (*img).width = width;
    (*img).height = height;
    (*img).icc_n = icc_n;
    memset(
        (*img).dict.as_mut_ptr().cast(),
        0,
        ::core::mem::size_of::<[::core::ffi::c_char; 192]>(),
    );
    memcpy((*img).dict.as_mut_ptr().cast(), dict_slice.as_ptr().cast(), dict_len);
    pbuf_append(&raw mut (*img).data, data_slice.as_ptr().cast(), data_slice.len());
    pbuf_append(&raw mut (*img).smask, smask_slice.as_ptr().cast(), smask_slice.len());
    pbuf_append(&raw mut (*img).icc, icc_slice.as_ptr().cast(), icc_slice.len());
    let _ = std::fs::File::open(path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    true
}
unsafe fn img_cache_store(path: &std::path::Path, img: *const pdf_image) {
    let Some(dir) = path.parent() else {
        return;
    };
    use std::os::unix::fs::DirBuilderExt;
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_err()
    {
        return;
    }
    let dict_bytes = std::ffi::CStr::from_ptr((*img).dict.as_ptr()).to_bytes();
    let data_bytes = if (*img).data.len > 0 && !(*img).data.data.is_null() {
        std::slice::from_raw_parts((*img).data.data, (*img).data.len)
    } else {
        &[]
    };
    let smask_bytes = if (*img).smask.len > 0 && !(*img).smask.data.is_null() {
        std::slice::from_raw_parts((*img).smask.data, (*img).smask.len)
    } else {
        &[]
    };
    let icc_bytes = if (*img).icc.len > 0 && !(*img).icc.data.is_null() {
        std::slice::from_raw_parts((*img).icc.data, (*img).icc.len)
    } else {
        &[]
    };
    let mut out = Vec::with_capacity(48 + dict_bytes.len() + data_bytes.len() + smask_bytes.len() + icc_bytes.len());
    out.extend_from_slice(IMG_CACHE_MAGIC);
    out.extend_from_slice(&(*img).width.to_le_bytes());
    out.extend_from_slice(&(*img).height.to_le_bytes());
    out.extend_from_slice(&(*img).icc_n.to_le_bytes());
    out.extend_from_slice(&(dict_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&(smask_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&(icc_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(dict_bytes);
    out.extend_from_slice(data_bytes);
    out.extend_from_slice(smask_bytes);
    out.extend_from_slice(icc_bytes);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&tmp, &out).is_ok() {
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        } else {
            img_cache_prune(dir);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}
fn img_cache_prune(dir: &std::path::Path) {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("pimg") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        entries.push((modified, meta.len(), path));
    }
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    if entries.len() <= IMG_CACHE_MAX_FILES && total <= IMG_CACHE_MAX_BYTES {
        return;
    }
    entries.sort();
    let mut count = entries.len();
    for (_, len, path) in entries {
        if count <= IMG_CACHE_MAX_FILES && total <= IMG_CACHE_MAX_BYTES {
            break;
        }
        let _ = std::fs::remove_file(path);
        count -= 1;
        total -= len;
    }
}
unsafe fn png16(data:&[u8],img:*mut pdf_image,name:*const ::core::ffi::c_char,pdftex:bool)->Option<()> {
    let cache = img_cache_path(data, name, pdftex);
    if let Some(ref p) = cache {
        if img_cache_load(p, img) {
            return Some(());
        }
    }
    let mut decoded=png_highcolor::decode(data)?;
    let mut has_srgb = false;
    let mut gama_val = 0u32;
    let mut iccp_raw: Option<Vec<u8>> = None;
    if !pdftex {
        let mut at = 8usize;
        while at + 12 <= data.len() {
            let n = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
            let Some(body) = data.get(at + 8..at + 8 + n) else { break };
            match &data[at + 4..at + 8] {
                b"sRGB" => has_srgb = true,
                b"gAMA" if body.len() == 4 => {
                    gama_val = u32::from_be_bytes(body.try_into().unwrap());
                }
                b"iCCP" if iccp_raw.is_none() => {
                    iccp_raw = inflate_png_iccp(body);
                }
                b"IEND" => break,
                _ => {}
            }
            at += n + 12;
        }
        if let Some(prof) = iccp_raw.filter(|p| icc_profile_matches(p, decoded.channels as i32)) {
            pbuf_append(&raw mut (*img).icc, prof.as_ptr().cast(), prof.len());
            (*img).icc_n = decoded.channels as i32;
        }
    }
    let exponent = if IMAGE_APPLY_GAMMA != 0 {
        png_gamma(data)
    } else if !pdftex {
        xetex_png_gamma(gama_val, (*img).icc_n != 0, has_srgb)
    } else {
        1.0
    };
    if (exponent-1.).abs()>1e-10{for pixel in decoded.color.chunks_exact_mut(2){let n=u16::from_be_bytes([pixel[0],pixel[1]]);let value=((n as f64/65535.).powf(exponent)*65535.+0.5).clamp(0.,65535.) as u16;pixel.copy_from_slice(&value.to_be_bytes());}}
    if pbuf_deflate(&raw mut (*img).data,decoded.color.as_ptr(),decoded.color.len(),1)!=0{return None}
    if decoded.alpha.iter().any(|b|*b!=255){if pbuf_deflate(&raw mut (*img).smask,decoded.alpha.as_ptr(),decoded.alpha.len(),1)!=0{return None}}
    (*img).width=decoded.width as i32;(*img).height=decoded.height as i32;
    snprintf((*img).dict.as_mut_ptr(),(*img).dict.len(),b"/Width %u/Height %u/ColorSpace/%s/BitsPerComponent 16\0".as_ptr().cast(),decoded.width,decoded.height,if decoded.channels==1{b"DeviceGray\0".as_ptr().cast::<::core::ffi::c_char>()}else{b"DeviceRGB\0".as_ptr().cast()});
    if let Some(ref p) = cache {
        img_cache_store(p, img);
    }
    Some(())
}
extern "C" {
    fn malloc(__size: size_t) -> *mut ::core::ffi::c_void;
    fn realloc(
        __ptr: *mut ::core::ffi::c_void,
        __size: size_t,
    ) -> *mut ::core::ffi::c_void;
    fn free(__ptr: *mut ::core::ffi::c_void);
    fn abort() -> !;
    fn abs(__x: ::core::ffi::c_int) -> ::core::ffi::c_int;
    fn memcpy(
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
    fn pbuf_printf(b: *mut pbuf, fmt: *const ::core::ffi::c_char, ...);
    fn pbuf_deflate(
        out: *mut pbuf,
        data: *const ::core::ffi::c_uchar,
        len: size_t,
        level: ::core::ffi::c_int,
    ) -> ::core::ffi::c_int;
    fn pbuf_inflate(
        out: *mut pbuf,
        data: *const ::core::ffi::c_uchar,
        len: size_t,
    ) -> ::core::ffi::c_int;
    fn pbuf_validate_png_idat(
        data: *const ::core::ffi::c_uchar,
        len: size_t,
        row_bytes: size_t,
        height: size_t,
    ) -> ::core::ffi::c_int;
    fn snprintf(
        __s: *mut ::core::ffi::c_char,
        __maxlen: size_t,
        __format: *const ::core::ffi::c_char,
        ...
    ) -> ::core::ffi::c_int;
    fn crc32(
        crc: ::core::ffi::c_ulong,
        buf: *const ::core::ffi::c_uchar,
        len: ::core::ffi::c_uint,
    ) -> ::core::ffi::c_ulong;
    fn pitex_img_info_read_ex(
        data: *const ::core::ffi::c_uchar,
        len: size_t,
        out: *mut pitex_img_info,
        has_density: *mut bool,
    ) -> ::core::ffi::c_int;
}
pub type size_t = usize;
pub type __int32_t = i32;
pub type __uint32_t = u32;
pub type int32_t = __int32_t;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pbuf {
    pub data: *mut ::core::ffi::c_uchar,
    pub len: size_t,
    pub cap: size_t,
}
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pdf_image {
    pub ok: bool,
    pub width: ::core::ffi::c_int,
    pub height: ::core::ffi::c_int,
    pub xdpi: ::core::ffi::c_double,
    pub ydpi: ::core::ffi::c_double,
    pub has_density: bool,
    pub dict: [::core::ffi::c_char; 192],
    pub dct: bool,
    pub data: pbuf,
    pub smask: pbuf,
    pub icc: pbuf,
    pub icc_n: ::core::ffi::c_int,
}
pub type uint32_t = __uint32_t;
pub const PITEX_IMG_BMP: pitex_img_kind = 3;
pub const PITEX_IMG_JPEG: pitex_img_kind = 2;
pub const PITEX_IMG_PNG: pitex_img_kind = 1;
pub type pitex_img_kind = ::core::ffi::c_uint;
pub const PITEX_IMG_NONE: pitex_img_kind = 0;
#[derive(Copy, Clone)]
#[repr(C)]
pub struct pitex_img_info {
    pub kind: pitex_img_kind,
    pub width: ::core::ffi::c_uint,
    pub height: ::core::ffi::c_uint,
    pub xdpi: ::core::ffi::c_double,
    pub ydpi: ::core::ffi::c_double,
}
pub const true_0: ::core::ffi::c_int = 1 as ::core::ffi::c_int;
pub const false_0: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
pub const NULL: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<
    ::core::ffi::c_void,
>();
pub const NULL_0: *mut ::core::ffi::c_void = ::core::ptr::null_mut::<
    ::core::ffi::c_void,
>();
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
unsafe extern "C" fn pbuf_free(mut b: *mut pbuf) {
    free((*b).data as *mut ::core::ffi::c_void);
    (*b).data = ::core::ptr::null_mut::<::core::ffi::c_uchar>();
    (*b).cap = 0 as size_t;
    (*b).len = (*b).cap;
}
unsafe extern "C" fn be32(mut p: *const ::core::ffi::c_uchar) -> uint32_t {
    return (*p.offset(0 as ::core::ffi::c_int as isize) as uint32_t)
        << 24 as ::core::ffi::c_int
        | (*p.offset(1 as ::core::ffi::c_int as isize) as uint32_t)
            << 16 as ::core::ffi::c_int
        | (*p.offset(2 as ::core::ffi::c_int as isize) as uint32_t)
            << 8 as ::core::ffi::c_int
        | *p.offset(3 as ::core::ffi::c_int as isize) as uint32_t;
}
unsafe extern "C" fn be16(mut p: *const ::core::ffi::c_uchar) -> ::core::ffi::c_uint {
    return (*p.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_uint)
        << 8 as ::core::ffi::c_int
        | *p.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_uint;
}
unsafe extern "C" fn le32(mut p: *const ::core::ffi::c_uchar) -> uint32_t {
    return (*p.offset(3 as ::core::ffi::c_int as isize) as uint32_t)
        << 24 as ::core::ffi::c_int
        | (*p.offset(2 as ::core::ffi::c_int as isize) as uint32_t)
            << 16 as ::core::ffi::c_int
        | (*p.offset(1 as ::core::ffi::c_int as isize) as uint32_t)
            << 8 as ::core::ffi::c_int
        | *p.offset(0 as ::core::ffi::c_int as isize) as uint32_t;
}
unsafe extern "C" fn le16(mut p: *const ::core::ffi::c_uchar) -> ::core::ffi::c_uint {
    return (*p.offset(1 as ::core::ffi::c_int as isize) as ::core::ffi::c_uint)
        << 8 as ::core::ffi::c_int
        | *p.offset(0 as ::core::ffi::c_int as isize) as ::core::ffi::c_uint;
}
#[no_mangle]
pub unsafe extern "C" fn image_free(mut img: *mut pdf_image) {
    pbuf_free(&raw mut (*img).data);
    pbuf_free(&raw mut (*img).smask);
    pbuf_free(&raw mut (*img).icc);
    memset(
        img as *mut ::core::ffi::c_void,
        0 as ::core::ffi::c_int,
        ::core::mem::size_of::<pdf_image>() as size_t,
    );
}
unsafe extern "C" fn paeth(
    mut a: ::core::ffi::c_int,
    mut b: ::core::ffi::c_int,
    mut c: ::core::ffi::c_int,
) -> ::core::ffi::c_int {
    let mut p: ::core::ffi::c_int = a + b - c;
    let mut pa: ::core::ffi::c_int = abs(p - a);
    let mut pb: ::core::ffi::c_int = abs(p - b);
    let mut pc: ::core::ffi::c_int = abs(p - c);
    return if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
}
unsafe extern "C" fn unfilter(
    mut raw: *mut ::core::ffi::c_uchar,
    mut rawlen: size_t,
    mut pos: *mut size_t,
    mut stride: size_t,
    mut h: ::core::ffi::c_int,
    mut bpp: ::core::ffi::c_int,
    mut out: *mut ::core::ffi::c_uchar,
) -> bool {
    let mut prev: *mut ::core::ffi::c_uchar = ::core::ptr::null_mut::<
        ::core::ffi::c_uchar,
    >();
    let mut y: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while y < h {
        if (*pos).wrapping_add(1 as size_t).wrapping_add(stride) > rawlen {
            return false_0 != 0;
        }
        let fresh0 = *pos;
        *pos = (*pos).wrapping_add(1);
        let mut type_0: ::core::ffi::c_int = *raw.offset(fresh0 as isize)
            as ::core::ffi::c_int;
        let mut src: *mut ::core::ffi::c_uchar = raw.offset(*pos as isize);
        let mut dst: *mut ::core::ffi::c_uchar = out
            .offset((y as size_t).wrapping_mul(stride) as isize);
        let mut i: size_t = 0 as size_t;
        while i < stride {
            let mut a: ::core::ffi::c_int = if i >= bpp as size_t {
                *dst.offset(i.wrapping_sub(bpp as size_t) as isize) as ::core::ffi::c_int
            } else {
                0 as ::core::ffi::c_int
            };
            let mut b: ::core::ffi::c_int = if !prev.is_null() {
                *prev.offset(i as isize) as ::core::ffi::c_int
            } else {
                0 as ::core::ffi::c_int
            };
            let mut c: ::core::ffi::c_int = if !prev.is_null() && i >= bpp as size_t {
                *prev.offset(i.wrapping_sub(bpp as size_t) as isize)
                    as ::core::ffi::c_int
            } else {
                0 as ::core::ffi::c_int
            };
            let mut x: ::core::ffi::c_int = *src.offset(i as isize)
                as ::core::ffi::c_int;
            match type_0 {
                1 => {
                    x += a;
                }
                2 => {
                    x += b;
                }
                3 => {
                    x += a + b >> 1 as ::core::ffi::c_int;
                }
                4 => {
                    x += paeth(a, b, c);
                }
                _ => {}
            }
            *dst.offset(i as isize) = x as ::core::ffi::c_uchar;
            i = i.wrapping_add(1);
        }
        *pos = (*pos).wrapping_add(stride);
        prev = dst;
        y += 1;
    }
    return true_0 != 0;
}
unsafe extern "C" fn sample(
    mut row: *const ::core::ffi::c_uchar,
    mut idx: ::core::ffi::c_int,
    mut bd: ::core::ffi::c_int,
) -> ::core::ffi::c_uint {
    if bd == 8 as ::core::ffi::c_int {
        return *row.offset(idx as isize) as ::core::ffi::c_uint;
    }
    if bd == 16 as ::core::ffi::c_int {
        return *row.offset((idx * 2 as ::core::ffi::c_int) as isize)
            as ::core::ffi::c_uint;
    }
    let mut bit: ::core::ffi::c_int = idx * bd;
    return (*row.offset((bit >> 3 as ::core::ffi::c_int) as isize) as ::core::ffi::c_int
        >> 8 as ::core::ffi::c_int - bd - (bit & 7 as ::core::ffi::c_int))
        as ::core::ffi::c_uint
        & ((1 as ::core::ffi::c_uint) << bd).wrapping_sub(1 as ::core::ffi::c_uint);
}
unsafe extern "C" fn sample16(
    mut row: *const ::core::ffi::c_uchar,
    mut idx: ::core::ffi::c_int,
    mut bd: ::core::ffi::c_int,
) -> ::core::ffi::c_uint {
    if bd == 16 as ::core::ffi::c_int {
        return be16(row.offset((idx * 2 as ::core::ffi::c_int) as isize));
    }
    return sample(row, idx, bd);
}
unsafe extern "C" fn png_encode(
    mut d: *const ::core::ffi::c_uchar,
    mut n: size_t,
    mut img: *mut pdf_image,
    mut warnings: *mut pbuf,
    mut name: *const ::core::ffi::c_char,
) -> ::core::ffi::c_int {
    if n < 33 as size_t {
        return -(1 as ::core::ffi::c_int);
    }
    let mut w: uint32_t = be32(d.offset(16 as ::core::ffi::c_int as isize));
    let mut h: uint32_t = be32(d.offset(20 as ::core::ffi::c_int as isize));
    let mut bd: ::core::ffi::c_int = *d.offset(24 as ::core::ffi::c_int as isize)
        as ::core::ffi::c_int;
    let mut ct: ::core::ffi::c_int = *d.offset(25 as ::core::ffi::c_int as isize)
        as ::core::ffi::c_int;
    let mut interlace: ::core::ffi::c_int = *d.offset(28 as ::core::ffi::c_int as isize)
        as ::core::ffi::c_int;
    if w == 0 as uint32_t || h == 0 as uint32_t || w > 30000 as uint32_t
        || h > 30000 as uint32_t
    {
        return -(1 as ::core::ffi::c_int);
    }
    let mut channels: ::core::ffi::c_int = if ct == 0 as ::core::ffi::c_int {
        1 as ::core::ffi::c_int
    } else if ct == 2 as ::core::ffi::c_int {
        3 as ::core::ffi::c_int
    } else if ct == 3 as ::core::ffi::c_int {
        1 as ::core::ffi::c_int
    } else if ct == 4 as ::core::ffi::c_int {
        2 as ::core::ffi::c_int
    } else if ct == 6 as ::core::ffi::c_int {
        4 as ::core::ffi::c_int
    } else {
        0 as ::core::ffi::c_int
    };
    if channels == 0
        || bd != 1 as ::core::ffi::c_int && bd != 2 as ::core::ffi::c_int
            && bd != 4 as ::core::ffi::c_int && bd != 8 as ::core::ffi::c_int
            && bd != 16 as ::core::ffi::c_int
    {
        return -(1 as ::core::ffi::c_int);
    }
    let pdftex = pitex_preview_engine::select_program(None) == "pdflatex";
    if bd==16 && IMAGE_HIGHCOLOR!=0 {return if png16(std::slice::from_raw_parts(d,n),img,name,pdftex).is_some(){0}else{-1};}
    let mut idat: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    let mut palette: [::core::ffi::c_uchar; 768] = [
        0 as ::core::ffi::c_int as ::core::ffi::c_uchar,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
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
    let mut palpha: [::core::ffi::c_uchar; 256] = [0; 256];
    memset(
        &raw mut palpha as *mut ::core::ffi::c_uchar as *mut ::core::ffi::c_void,
        255 as ::core::ffi::c_int,
        ::core::mem::size_of::<[::core::ffi::c_uchar; 256]>() as size_t,
    );
    let mut npal: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    let mut has_trns: bool = false_0 != 0;
    let mut trns_key: [::core::ffi::c_uint; 3] = [
        0 as ::core::ffi::c_int as ::core::ffi::c_uint,
        0,
        0,
    ];
    let mut pos: size_t = 8 as size_t;
    let mut seen_iend = false;
    let mut truncated = false;
    let mut idat_crc_ok = true;
    let mut has_srgb = false;
    let mut gama_val: u32 = 0;
    let mut iccp_raw: Option<Vec<u8>> = None;
    let file_slice = std::slice::from_raw_parts(d, n);
    while pos < n {
        if pos.wrapping_add(12 as size_t) > n {
            truncated = true;
            break;
        }
        let mut len: uint32_t = be32(d.offset(pos as isize));
        let mut type_0: *const ::core::ffi::c_uchar = d
            .offset(pos as isize)
            .offset(4 as ::core::ffi::c_int as isize);
        let mut data: *const ::core::ffi::c_uchar = d
            .offset(pos as isize)
            .offset(8 as ::core::ffi::c_int as isize);
        if len as size_t > n.wrapping_sub(pos).wrapping_sub(12 as size_t) {
            truncated = true;
            break;
        }
        if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"IDAT\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0
        {
            let expected_crc = be32(data.offset(len as isize));
            let actual_crc = zlib_crc32(&file_slice[pos + 4..pos + 8 + len as usize]);
            if actual_crc != expected_crc {
                idat_crc_ok = false;
            }
            pbuf_append(
                &raw mut idat,
                data as *const ::core::ffi::c_void,
                len as size_t,
            );
        } else if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"PLTE\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0
        {
            npal = (if len.wrapping_div(3 as uint32_t) > 256 as uint32_t {
                256 as uint32_t
            } else {
                len.wrapping_div(3 as uint32_t)
            }) as ::core::ffi::c_int;
            memcpy(
                &raw mut palette as *mut ::core::ffi::c_uchar
                    as *mut ::core::ffi::c_void,
                data as *const ::core::ffi::c_void,
                (npal as size_t).wrapping_mul(3 as size_t),
            );
        } else if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"tRNS\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0
        {
            has_trns = true_0 != 0;
            if ct == 3 as ::core::ffi::c_int {
                memcpy(
                    &raw mut palpha as *mut ::core::ffi::c_uchar
                        as *mut ::core::ffi::c_void,
                    data as *const ::core::ffi::c_void,
                    (if len > 256 as uint32_t { 256 as uint32_t } else { len }) as size_t,
                );
            } else if ct == 0 as ::core::ffi::c_int && len >= 2 as uint32_t {
                trns_key[0 as ::core::ffi::c_int as usize] = be16(data);
            } else if ct == 2 as ::core::ffi::c_int && len >= 6 as uint32_t {
                trns_key[0 as ::core::ffi::c_int as usize] = be16(data);
                trns_key[1 as ::core::ffi::c_int as usize] = be16(
                    data.offset(2 as ::core::ffi::c_int as isize),
                );
                trns_key[2 as ::core::ffi::c_int as usize] = be16(
                    data.offset(4 as ::core::ffi::c_int as isize),
                );
            }
        } else if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"sRGB\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0
        {
            has_srgb = true;
        } else if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"gAMA\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0 && len == 4 as uint32_t
        {
            gama_val = be32(data);
        } else if !pdftex
            && iccp_raw.is_none()
            && memcmp(
                type_0 as *const ::core::ffi::c_void,
                b"iCCP\0" as *const u8 as *const ::core::ffi::c_char
                    as *const ::core::ffi::c_void,
                4 as size_t,
            ) == 0
        {
            iccp_raw = inflate_png_iccp(&file_slice[pos + 8..pos + 8 + len as usize]);
        } else if memcmp(
            type_0 as *const ::core::ffi::c_void,
            b"IEND\0" as *const u8 as *const ::core::ffi::c_char
                as *const ::core::ffi::c_void,
            4 as size_t,
        ) == 0
        {
            if len == 0 as uint32_t {
                seen_iend = true;
            }
            break;
        }
        pos = pos.wrapping_add((12 as uint32_t).wrapping_add(len) as size_t);
    }
    if truncated || !seen_iend || idat.len == 0 {
        pbuf_free(&raw mut idat);
        return -(1 as ::core::ffi::c_int);
    }
    let mut gray: bool = ct == 0 as ::core::ffi::c_int || ct == 4 as ::core::ffi::c_int;
    let mut outc: ::core::ffi::c_int = if gray as ::core::ffi::c_int != 0 {
        1 as ::core::ffi::c_int
    } else {
        3 as ::core::ffi::c_int
    };
    if !pdftex {
        if let Some(prof) = iccp_raw.filter(|p| icc_profile_matches(p, outc)) {
            pbuf_append(&raw mut (*img).icc, prof.as_ptr().cast(), prof.len());
            (*img).icc_n = outc;
        }
    }
    let exponent = if IMAGE_APPLY_GAMMA != 0 {
        png_gamma(file_slice)
    } else if !pdftex {
        xetex_png_gamma(gama_val, (*img).icc_n != 0, has_srgb)
    } else {
        1.0
    };
    let comp_method = *d.offset(26 as isize);
    let filter_method = *d.offset(27 as isize);
    let row_bytes = (w as usize)
        .checked_mul(channels as usize)
        .and_then(|s| s.checked_add(1));
    if bd == 8
        && (ct == 0 || ct == 2)
        && interlace == 0
        && comp_method == 0
        && filter_method == 0
        && !has_trns
        && (exponent - 1.0).abs() <= 1e-10
    {
        if !idat_crc_ok
            || row_bytes.is_none_or(|rb| {
                pbuf_validate_png_idat(idat.data, idat.len, rb, h as size_t) != 0
            })
        {
            pbuf_free(&raw mut idat);
            return -(1 as ::core::ffi::c_int);
        }
        (*img).data = idat;
        (*img).width = w as ::core::ffi::c_int;
        (*img).height = h as ::core::ffi::c_int;
        snprintf(
            &raw mut (*img).dict as *mut ::core::ffi::c_char,
            ::core::mem::size_of::<[::core::ffi::c_char; 192]>() as size_t,
            b"/Width %u/Height %u/ColorSpace/%s/BitsPerComponent 8/DecodeParms<</Predictor 15/Colors %d/BitsPerComponent 8/Columns %u>>\0"
                as *const u8 as *const ::core::ffi::c_char,
            w,
            h,
            if gray {
                b"DeviceGray\0" as *const u8 as *const ::core::ffi::c_char
            } else {
                b"DeviceRGB\0" as *const u8 as *const ::core::ffi::c_char
            },
            outc,
            w,
        );
        return 0 as ::core::ffi::c_int;
    }
    let cache = img_cache_path(file_slice, name, pdftex);
    if let Some(ref p) = cache {
        if img_cache_load(p, img) {
            pbuf_free(&raw mut idat);
            return 0 as ::core::ffi::c_int;
        }
    }
    let mut raw: pbuf = pbuf {
        data: ::core::ptr::null_mut::<::core::ffi::c_uchar>(),
        len: 0,
        cap: 0,
    };
    if pbuf_inflate(&raw mut raw, idat.data, idat.len) != 0 as ::core::ffi::c_int
    {
        pbuf_free(&raw mut idat);
        pbuf_free(&raw mut raw);
        return -(1 as ::core::ffi::c_int);
    }
    pbuf_free(&raw mut idat);
    static mut ax0: [::core::ffi::c_int; 7] = [
        0 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
        1 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
    ];
    static mut ay0: [::core::ffi::c_int; 7] = [
        0 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
        0 as ::core::ffi::c_int,
        1 as ::core::ffi::c_int,
    ];
    static mut adx: [::core::ffi::c_int; 7] = [
        8 as ::core::ffi::c_int,
        8 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
        1 as ::core::ffi::c_int,
    ];
    static mut ady: [::core::ffi::c_int; 7] = [
        8 as ::core::ffi::c_int,
        8 as ::core::ffi::c_int,
        8 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        4 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
        2 as ::core::ffi::c_int,
    ];
    let mut passes: ::core::ffi::c_int = if interlace != 0 {
        7 as ::core::ffi::c_int
    } else {
        1 as ::core::ffi::c_int
    };
    let mut expected: size_t = 0 as size_t;
    let mut ep: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while ep < passes {
        let x0: ::core::ffi::c_int = if interlace != 0 { ax0[ep as usize] } else { 0 };
        let y0: ::core::ffi::c_int = if interlace != 0 { ay0[ep as usize] } else { 0 };
        let dx: ::core::ffi::c_int = if interlace != 0 { adx[ep as usize] } else { 1 };
        let dy: ::core::ffi::c_int = if interlace != 0 { ady[ep as usize] } else { 1 };
        if (x0 as uint32_t) < w && (y0 as uint32_t) < h {
            let pw: size_t = ((w - x0 as uint32_t) + dx as uint32_t - 1) as size_t / dx as size_t;
            let ph: size_t = ((h - y0 as uint32_t) + dy as uint32_t - 1) as size_t / dy as size_t;
            let stride: size_t = (pw * channels as size_t * bd as size_t + 7) / 8;
            let Some(pass_bytes) = stride.checked_add(1).and_then(|r| ph.checked_mul(r)) else {
                pbuf_free(&raw mut raw);
                return -(1 as ::core::ffi::c_int);
            };
            let Some(next) = expected.checked_add(pass_bytes) else {
                pbuf_free(&raw mut raw);
                return -(1 as ::core::ffi::c_int);
            };
            expected = next;
        }
        ep += 1;
    }
    if raw.len < expected {
        pbuf_free(&raw mut raw);
        return -(1 as ::core::ffi::c_int);
    }
    let mut alpha: bool = ct == 4 as ::core::ffi::c_int || ct == 6 as ::core::ffi::c_int
        || has_trns as ::core::ffi::c_int != 0;
    let mut npix: size_t = (w as size_t).wrapping_mul(h as size_t);
    let mut color: *mut ::core::ffi::c_uchar = malloc(npix.wrapping_mul(outc as size_t))
        as *mut ::core::ffi::c_uchar;
    let mut amask: *mut ::core::ffi::c_uchar = (if alpha as ::core::ffi::c_int != 0 {
        malloc(npix)
    } else {
        NULL_0
    }) as *mut ::core::ffi::c_uchar;
    if color.is_null() || alpha as ::core::ffi::c_int != 0 && amask.is_null() {
        abort();
    }
    if !amask.is_null() {
        memset(amask as *mut ::core::ffi::c_void, 255 as ::core::ffi::c_int, npix);
    }
    let mut rpos: size_t = 0 as size_t;
    let mut bpp: ::core::ffi::c_int = (channels * bd + 7 as ::core::ffi::c_int)
        / 8 as ::core::ffi::c_int;
    let mut ok: bool = true_0 != 0;
    let mut maxv: ::core::ffi::c_uint = ((1 as ::core::ffi::c_uint)
        << (if bd == 16 as ::core::ffi::c_int { 8 as ::core::ffi::c_int } else { bd }))
        .wrapping_sub(1 as ::core::ffi::c_uint);
    let mut p: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while p < passes && ok as ::core::ffi::c_int != 0 {
        let mut x0: ::core::ffi::c_int = if interlace != 0 {
            ax0[p as usize]
        } else {
            0 as ::core::ffi::c_int
        };
        let mut y0: ::core::ffi::c_int = if interlace != 0 {
            ay0[p as usize]
        } else {
            0 as ::core::ffi::c_int
        };
        let mut dx: ::core::ffi::c_int = if interlace != 0 {
            adx[p as usize]
        } else {
            1 as ::core::ffi::c_int
        };
        let mut dy: ::core::ffi::c_int = if interlace != 0 {
            ady[p as usize]
        } else {
            1 as ::core::ffi::c_int
        };
        let mut pw: ::core::ffi::c_int = w
            .wrapping_sub(x0 as uint32_t)
            .wrapping_add(dx as uint32_t)
            .wrapping_sub(1 as uint32_t)
            .wrapping_div(dx as uint32_t) as ::core::ffi::c_int;
        let mut ph: ::core::ffi::c_int = h
            .wrapping_sub(y0 as uint32_t)
            .wrapping_add(dy as uint32_t)
            .wrapping_sub(1 as uint32_t)
            .wrapping_div(dy as uint32_t) as ::core::ffi::c_int;
        if !(x0 as uint32_t >= w || y0 as uint32_t >= h || pw <= 0 as ::core::ffi::c_int
            || ph <= 0 as ::core::ffi::c_int)
        {
            let mut stride: size_t = (pw as size_t)
                .wrapping_mul(channels as size_t)
                .wrapping_mul(bd as size_t)
                .wrapping_add(7 as size_t)
                .wrapping_div(8 as size_t);
            let mut rows: *mut ::core::ffi::c_uchar = malloc(
                stride.wrapping_mul(ph as size_t).wrapping_add(1 as size_t),
            ) as *mut ::core::ffi::c_uchar;
            if rows.is_null() {
                abort();
            }
            ok = unfilter(raw.data, raw.len, &raw mut rpos, stride, ph, bpp, rows);
            let mut yy: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
            while ok as ::core::ffi::c_int != 0 && yy < ph {
                let mut row: *const ::core::ffi::c_uchar = rows
                    .offset((yy as size_t).wrapping_mul(stride) as isize);
                let mut xx: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
                while xx < pw {
                    let mut o: size_t = ((y0 + yy * dy) as size_t)
                        .wrapping_mul(w as size_t)
                        .wrapping_add((x0 + xx * dx) as size_t);
                    if ct == 3 as ::core::ffi::c_int {
                        let mut idx: ::core::ffi::c_uint = sample(row, xx, bd);
                        memcpy(
                            color.offset(o.wrapping_mul(3 as size_t) as isize)
                                as *mut ::core::ffi::c_void,
                            (&raw mut palette as *mut ::core::ffi::c_uchar)
                                .offset(
                                    (if idx < 256 as ::core::ffi::c_uint {
                                        idx
                                    } else {
                                        0 as ::core::ffi::c_uint
                                    })
                                        .wrapping_mul(3 as ::core::ffi::c_uint) as isize,
                                ) as *const ::core::ffi::c_void,
                            3 as size_t,
                        );
                        if !amask.is_null() {
                            *amask.offset(o as isize) = palpha[(idx
                                & 255 as ::core::ffi::c_uint) as usize];
                        }
                    } else if gray {
                        let mut v: ::core::ffi::c_uint = sample(row, xx * channels, bd);
                        *color.offset(o as isize) = (if bd >= 8 as ::core::ffi::c_int {
                            v
                        } else {
                            v.wrapping_mul(255 as ::core::ffi::c_uint).wrapping_div(maxv)
                        }) as ::core::ffi::c_uchar;
                        if ct == 4 as ::core::ffi::c_int {
                            *amask.offset(o as isize) = sample(
                                row,
                                xx * channels + 1 as ::core::ffi::c_int,
                                bd,
                            ) as ::core::ffi::c_uchar;
                        } else if has_trns as ::core::ffi::c_int != 0
                            && sample16(row, xx, bd)
                                == trns_key[0 as ::core::ffi::c_int as usize]
                        {
                            *amask.offset(o as isize) = 0 as ::core::ffi::c_uchar;
                        }
                    } else {
                        let mut c: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
                        while c < 3 as ::core::ffi::c_int {
                            *color
                                .offset(
                                    o.wrapping_mul(3 as size_t).wrapping_add(c as size_t)
                                        as isize,
                                ) = sample(row, xx * channels + c, bd)
                                as ::core::ffi::c_uchar;
                            c += 1;
                        }
                        if ct == 6 as ::core::ffi::c_int {
                            *amask.offset(o as isize) = sample(
                                row,
                                xx * channels + 3 as ::core::ffi::c_int,
                                bd,
                            ) as ::core::ffi::c_uchar;
                        } else if has_trns as ::core::ffi::c_int != 0
                            && sample16(row, xx * 3 as ::core::ffi::c_int, bd)
                                == trns_key[0 as ::core::ffi::c_int as usize]
                            && sample16(
                                row,
                                xx * 3 as ::core::ffi::c_int + 1 as ::core::ffi::c_int,
                                bd,
                            ) == trns_key[1 as ::core::ffi::c_int as usize]
                            && sample16(
                                row,
                                xx * 3 as ::core::ffi::c_int + 2 as ::core::ffi::c_int,
                                bd,
                            ) == trns_key[2 as ::core::ffi::c_int as usize]
                        {
                            *amask.offset(o as isize) = 0 as ::core::ffi::c_uchar;
                        }
                    }
                    xx += 1;
                }
                yy += 1;
            }
            free(rows as *mut ::core::ffi::c_void);
        }
        p += 1;
    }
    pbuf_free(&raw mut raw);
    if !ok {
        pbuf_printf(
            warnings,
            b"truncated PNG data: %s\n\0" as *const u8 as *const ::core::ffi::c_char,
            name,
        );
        free(color as *mut ::core::ffi::c_void);
        free(amask as *mut ::core::ffi::c_void);
        return -(1 as ::core::ffi::c_int);
    }
    if !amask.is_null() {
        let mut opaque: bool = true_0 != 0;
        let mut i: size_t = 0 as size_t;
        while i < npix && opaque as ::core::ffi::c_int != 0 {
            opaque = *amask.offset(i as isize) as ::core::ffi::c_int
                == 255 as ::core::ffi::c_int;
            i = i.wrapping_add(1);
        }
        if !opaque {
            pbuf_deflate(&raw mut (*img).smask, amask, npix, 1 as ::core::ffi::c_int);
        }
    }
    if (exponent-1.).abs()>1e-10 {for i in 0..npix*outc as usize {let value=*color.add(i) as f64/255.;*color.add(i)=(value.powf(exponent)*255.+0.5).clamp(0.,255.) as u8;}}
    pbuf_deflate(
        &raw mut (*img).data,
        color,
        npix.wrapping_mul(outc as size_t),
        1 as ::core::ffi::c_int,
    );
    free(color as *mut ::core::ffi::c_void);
    free(amask as *mut ::core::ffi::c_void);
    (*img).width = w as ::core::ffi::c_int;
    (*img).height = h as ::core::ffi::c_int;
    snprintf(
        &raw mut (*img).dict as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 192]>() as size_t,
        b"/Width %u/Height %u/ColorSpace/%s/BitsPerComponent 8\0" as *const u8
            as *const ::core::ffi::c_char,
        w,
        h,
        if gray as ::core::ffi::c_int != 0 {
            b"DeviceGray\0" as *const u8 as *const ::core::ffi::c_char
        } else {
            b"DeviceRGB\0" as *const u8 as *const ::core::ffi::c_char
        },
    );
    if let Some(ref p) = cache {
        img_cache_store(p, img);
    }
    return 0 as ::core::ffi::c_int;
}
unsafe extern "C" fn jpeg_encode(
    mut d: *const ::core::ffi::c_uchar,
    mut n: size_t,
    mut img: *mut pdf_image,
) -> ::core::ffi::c_int {
    let pdftex = pitex_preview_engine::select_program(None) == "pdflatex";
    let mut icc_total: usize = 0;
    let mut icc_chunks: Vec<Option<Vec<u8>>> = Vec::new();
    let mut pos: size_t = 2 as size_t;
    let mut adobe: bool = false_0 != 0;
    let mut comps: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while pos.wrapping_add(4 as size_t) <= n {
        if *d.offset(pos as isize) as ::core::ffi::c_int != 0xff as ::core::ffi::c_int {
            pos = pos.wrapping_add(1);
        } else {
            let mut m: ::core::ffi::c_uint = *d
                .offset(pos.wrapping_add(1 as size_t) as isize) as ::core::ffi::c_uint;
            if m == 0xff as ::core::ffi::c_uint || m == 0xd8 as ::core::ffi::c_uint
                || m >= 0xd0 as ::core::ffi::c_uint && m <= 0xd7 as ::core::ffi::c_uint
                || m == 0x1 as ::core::ffi::c_uint
            {
                pos = pos
                    .wrapping_add(
                        (if m == 0xff as ::core::ffi::c_uint {
                            1 as ::core::ffi::c_int
                        } else {
                            2 as ::core::ffi::c_int
                        }) as size_t,
                    );
            } else {
                if m == 0xd9 as ::core::ffi::c_uint || m == 0xda as ::core::ffi::c_uint {
                    break;
                }
                let mut len: ::core::ffi::c_uint = be16(
                    d.offset(pos as isize).offset(2 as ::core::ffi::c_int as isize),
                );
                if len < 2 as ::core::ffi::c_uint
                    || pos.wrapping_add(2 as size_t).wrapping_add(len as size_t) > n
                {
                    break;
                }
                let mut seg: *const ::core::ffi::c_uchar = d
                    .offset(pos as isize)
                    .offset(4 as ::core::ffi::c_int as isize);
                let slen: size_t = len.wrapping_sub(2 as ::core::ffi::c_uint) as size_t;
                if !pdftex
                    && m == 0xe2 as ::core::ffi::c_uint
                    && slen >= 14 as size_t
                    && memcmp(
                        seg as *const ::core::ffi::c_void,
                        b"ICC_PROFILE\0\0" as *const u8 as *const ::core::ffi::c_char
                            as *const ::core::ffi::c_void,
                        12 as size_t,
                    ) == 0 as ::core::ffi::c_int
                {
                    let seq = *seg.offset(12) as usize;
                    let total = *seg.offset(13) as usize;
                    if total >= 1 && seq >= 1 && seq <= total {
                        if icc_total == 0 {
                            icc_total = total;
                            icc_chunks = vec![None; total];
                        }
                        if icc_total == total {
                            icc_chunks[seq - 1] = Some(
                                std::slice::from_raw_parts(seg.offset(14), slen - 14).to_vec(),
                            );
                        }
                    }
                }
                if m == 0xee as ::core::ffi::c_uint && len >= 7 as ::core::ffi::c_uint
                    && memcmp(
                        seg as *const ::core::ffi::c_void,
                        b"Adobe\0" as *const u8 as *const ::core::ffi::c_char
                            as *const ::core::ffi::c_void,
                        5 as size_t,
                    ) == 0 as ::core::ffi::c_int
                {
                    adobe = true_0 != 0;
                }
                if m >= 0xc0 as ::core::ffi::c_uint && m <= 0xcf as ::core::ffi::c_uint
                    && m != 0xc4 as ::core::ffi::c_uint
                    && m != 0xc8 as ::core::ffi::c_uint
                    && m != 0xcc as ::core::ffi::c_uint
                    && len >= 8 as ::core::ffi::c_uint
                {
                    (*img).height = be16(seg.offset(1 as ::core::ffi::c_int as isize))
                        as ::core::ffi::c_int;
                    (*img).width = be16(seg.offset(3 as ::core::ffi::c_int as isize))
                        as ::core::ffi::c_int;
                    comps = *seg.offset(5 as ::core::ffi::c_int as isize)
                        as ::core::ffi::c_int;
                }
                pos = pos
                    .wrapping_add(
                        (2 as ::core::ffi::c_uint).wrapping_add(len) as size_t,
                    );
            }
        }
    }
    if (*img).width == 0 || (*img).height == 0
        || comps != 1 as ::core::ffi::c_int && comps != 3 as ::core::ffi::c_int
            && comps != 4 as ::core::ffi::c_int
    {
        return -(1 as ::core::ffi::c_int);
    }
    if !pdftex && icc_total > 0 && icc_chunks.iter().all(|c| c.is_some()) {
        let mut prof = Vec::new();
        for c in icc_chunks.into_iter().flatten() {
            prof.extend_from_slice(&c);
        }
        if icc_profile_matches(&prof, comps) {
            pbuf_append(&raw mut (*img).icc, prof.as_ptr().cast(), prof.len());
            (*img).icc_n = comps;
        }
    }
    snprintf(
        &raw mut (*img).dict as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 192]>() as size_t,
        b"/Width %d/Height %d/ColorSpace/%s/BitsPerComponent 8%s\0" as *const u8
            as *const ::core::ffi::c_char,
        (*img).width,
        (*img).height,
        if comps == 1 as ::core::ffi::c_int {
            b"DeviceGray\0" as *const u8 as *const ::core::ffi::c_char
        } else if comps == 3 as ::core::ffi::c_int {
            b"DeviceRGB\0" as *const u8 as *const ::core::ffi::c_char
        } else {
            b"DeviceCMYK\0" as *const u8 as *const ::core::ffi::c_char
        },
        if comps == 4 as ::core::ffi::c_int && (adobe as ::core::ffi::c_int != 0 || pdftex) {
            b"/Decode[1 0 1 0 1 0 1 0]\0" as *const u8 as *const ::core::ffi::c_char
        } else {
            b"\0" as *const u8 as *const ::core::ffi::c_char
        },
    );
    (*img).dct = true_0 != 0;
    pbuf_append(&raw mut (*img).data, d as *const ::core::ffi::c_void, n);
    return 0 as ::core::ffi::c_int;
}
unsafe extern "C" fn bmp_encode(
    mut d: *const ::core::ffi::c_uchar,
    mut n: size_t,
    mut img: *mut pdf_image,
    mut warnings: *mut pbuf,
    mut name: *const ::core::ffi::c_char,
) -> ::core::ffi::c_int {
    if n < 54 as size_t {
        return -(1 as ::core::ffi::c_int);
    }
    let mut off: uint32_t = le32(d.offset(10 as ::core::ffi::c_int as isize));
    let mut hsize: uint32_t = le32(d.offset(14 as ::core::ffi::c_int as isize));
    if hsize < 40 as uint32_t {
        pbuf_printf(
            warnings,
            b"unsupported BMP header: %s\n\0" as *const u8 as *const ::core::ffi::c_char,
            name,
        );
        return -(1 as ::core::ffi::c_int);
    }
    let mut w: int32_t = le32(d.offset(18 as ::core::ffi::c_int as isize)) as int32_t;
    let mut h: int32_t = le32(d.offset(22 as ::core::ffi::c_int as isize)) as int32_t;
    let mut bpp: ::core::ffi::c_uint = le16(d.offset(28 as ::core::ffi::c_int as isize));
    let mut comp: uint32_t = le32(d.offset(30 as ::core::ffi::c_int as isize));
    let mut ncol: uint32_t = le32(d.offset(46 as ::core::ffi::c_int as isize));
    let mut topdown: bool = h < 0 as int32_t;
    if h < 0 as int32_t {
        h = h.wrapping_neg();
    }
    if w <= 0 as int32_t || h <= 0 as int32_t || w > 30000 as int32_t
        || h > 30000 as int32_t || comp != 0 as uint32_t
        || bpp != 8 as ::core::ffi::c_uint && bpp != 24 as ::core::ffi::c_uint
            && bpp != 32 as ::core::ffi::c_uint
    {
        pbuf_printf(
            warnings,
            b"unsupported BMP variant (compressed or %u-bit): %s\n\0" as *const u8
                as *const ::core::ffi::c_char,
            bpp,
            name,
        );
        return -(1 as ::core::ffi::c_int);
    }
    let mut stride: size_t = (w as size_t)
        .wrapping_mul(bpp as size_t)
        .wrapping_add(31 as size_t)
        .wrapping_div(32 as size_t)
        .wrapping_mul(4 as size_t);
    if off as size_t > n
        || stride.wrapping_mul(h as size_t) > n.wrapping_sub(off as size_t)
    {
        return -(1 as ::core::ffi::c_int);
    }
    let pal_off: size_t = match (14 as size_t).checked_add(hsize as size_t) {
        Some(p) if p <= n => p,
        _ => return -(1 as ::core::ffi::c_int),
    };
    if bpp == 8 as ::core::ffi::c_uint {
        if pal_off.checked_add(4 as size_t).is_none_or(|end| end > n) {
            return -(1 as ::core::ffi::c_int);
        }
        if ncol == 0 as uint32_t {
            ncol = 256 as uint32_t;
        }
    }
    let cache = img_cache_path(
        std::slice::from_raw_parts(d, n),
        name,
        pitex_preview_engine::select_program(None) == "pdflatex",
    );
    if let Some(ref p) = cache {
        if img_cache_load(p, img) {
            return 0 as ::core::ffi::c_int;
        }
    }
    let mut rgb: *mut ::core::ffi::c_uchar = malloc(
        (w as size_t).wrapping_mul(h as size_t).wrapping_mul(3 as size_t),
    ) as *mut ::core::ffi::c_uchar;
    if rgb.is_null() {
        abort();
    }
    let mut y: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
    while (y as int32_t) < h {
        let mut row: *const ::core::ffi::c_uchar = d
            .offset(off as isize)
            .offset(
                stride
                    .wrapping_mul(
                        (if topdown as ::core::ffi::c_int != 0 {
                            y as int32_t
                        } else {
                            h - 1 as int32_t - y as int32_t
                        }) as size_t,
                    ) as isize,
            );
        let mut x: ::core::ffi::c_int = 0 as ::core::ffi::c_int;
        while (x as int32_t) < w {
            let mut o: *mut ::core::ffi::c_uchar = rgb
                .offset(
                    (y as size_t)
                        .wrapping_mul(w as size_t)
                        .wrapping_add(x as size_t)
                        .wrapping_mul(3 as size_t) as isize,
                );
            if bpp == 8 as ::core::ffi::c_uint {
                let mut i: ::core::ffi::c_uint = *row.offset(x as isize)
                    as ::core::ffi::c_uint;
                let idx: size_t = (if (i as uint32_t) < ncol {
                    i
                } else {
                    0 as ::core::ffi::c_uint
                }) as size_t;
                let entry_off: size_t = match pal_off
                    .checked_add(idx.wrapping_mul(4 as size_t))
                {
                    Some(pos)
                        if pos.checked_add(4 as size_t).is_some_and(|end| end <= n) =>
                    {
                        pos
                    }
                    _ => pal_off,
                };
                let mut c: *const ::core::ffi::c_uchar = d.offset(entry_off as isize);
                *o.offset(0 as ::core::ffi::c_int as isize) = *c
                    .offset(2 as ::core::ffi::c_int as isize);
                *o.offset(1 as ::core::ffi::c_int as isize) = *c
                    .offset(1 as ::core::ffi::c_int as isize);
                *o.offset(2 as ::core::ffi::c_int as isize) = *c
                    .offset(0 as ::core::ffi::c_int as isize);
            } else {
                let mut c_0: *const ::core::ffi::c_uchar = row
                    .offset(
                        (x as ::core::ffi::c_uint)
                            .wrapping_mul(bpp.wrapping_div(8 as ::core::ffi::c_uint))
                            as isize,
                    );
                *o.offset(0 as ::core::ffi::c_int as isize) = *c_0
                    .offset(2 as ::core::ffi::c_int as isize);
                *o.offset(1 as ::core::ffi::c_int as isize) = *c_0
                    .offset(1 as ::core::ffi::c_int as isize);
                *o.offset(2 as ::core::ffi::c_int as isize) = *c_0
                    .offset(0 as ::core::ffi::c_int as isize);
            }
            x += 1;
        }
        y += 1;
    }
    pbuf_deflate(
        &raw mut (*img).data,
        rgb,
        (w as size_t).wrapping_mul(h as size_t).wrapping_mul(3 as size_t),
        1 as ::core::ffi::c_int,
    );
    free(rgb as *mut ::core::ffi::c_void);
    (*img).width = w as ::core::ffi::c_int;
    (*img).height = h as ::core::ffi::c_int;
    snprintf(
        &raw mut (*img).dict as *mut ::core::ffi::c_char,
        ::core::mem::size_of::<[::core::ffi::c_char; 192]>() as size_t,
        b"/Width %d/Height %d/ColorSpace/DeviceRGB/BitsPerComponent 8\0" as *const u8
            as *const ::core::ffi::c_char,
        w,
        h,
    );
    if let Some(ref p) = cache {
        img_cache_store(p, img);
    }
    return 0 as ::core::ffi::c_int;
}
#[no_mangle]
pub unsafe extern "C" fn image_encode(
    mut data: *const ::core::ffi::c_uchar,
    mut len: size_t,
    mut name: *const ::core::ffi::c_char,
    mut out: *mut pdf_image,
    mut warnings: *mut pbuf,
) -> ::core::ffi::c_int {
    memset(
        out as *mut ::core::ffi::c_void,
        0 as ::core::ffi::c_int,
        ::core::mem::size_of::<pdf_image>() as size_t,
    );
    let mut info: pitex_img_info = pitex_img_info {
        kind: PITEX_IMG_NONE,
        width: 0,
        height: 0,
        xdpi: 0.,
        ydpi: 0.,
    };
    let mut has_density = false;
    if pitex_img_info_read_ex(data, len, &raw mut info, &raw mut has_density)
        != 0 as ::core::ffi::c_int
    {
        pbuf_printf(
            warnings,
            b"unrecognized image format: %s\n\0" as *const u8
                as *const ::core::ffi::c_char,
            name,
        );
        return -(1 as ::core::ffi::c_int);
    }
    (*out).xdpi = info.xdpi;
    (*out).ydpi = info.ydpi;
    (*out).has_density = has_density;
    let mut r: ::core::ffi::c_int = -(1 as ::core::ffi::c_int);
    match info.kind as ::core::ffi::c_uint {
        1 => {
            r = png_encode(data, len, out, warnings, name);
        }
        2 => {
            r = jpeg_encode(data, len, out);
        }
        3 => {
            r = bmp_encode(data, len, out, warnings, name);
        }
        _ => {}
    }
    if r != 0 as ::core::ffi::c_int {
        image_free(out);
        pbuf_printf(
            warnings,
            b"could not decode image: %s\n\0" as *const u8 as *const ::core::ffi::c_char,
            name,
        );
        return -(1 as ::core::ffi::c_int);
    }
    (*out).ok = true_0 != 0;
    return 0 as ::core::ffi::c_int;
}

#[cfg(test)]
mod r14_tests {
    use super::*;

    fn make_bmp(hsize: u32, w: i32, h: i32, bpp: u16, off: u32, tail: &[u8]) -> Vec<u8> {
        let total = (54 + tail.len()) as u32;
        let mut buf = Vec::with_capacity(total as usize);
        buf.extend_from_slice(b"BM");
        buf.extend_from_slice(&total.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&off.to_le_bytes());
        buf.extend_from_slice(&hsize.to_le_bytes());
        buf.extend_from_slice(&w.to_le_bytes());
        buf.extend_from_slice(&h.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&bpp.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&2835i32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(tail);
        buf
    }

    #[test]
    fn bmp_encode_rejects_out_of_bounds_palette_and_headers() {
        unsafe {
            let mut warn = pbuf {
                data: ::core::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut img: pdf_image = ::core::mem::zeroed();
            let name = b"bad.bmp\0".as_ptr().cast();

            let pe12 = make_bmp(0x100_0000, 1, 1, 8, 54, &[0u8; 10]);
            assert_eq!(pe12.len(), 64);
            assert_eq!(
                bmp_encode(pe12.as_ptr(), pe12.len(), &raw mut img, &raw mut warn, name),
                -1
            );
            image_free(&raw mut img);

            // 14 + 40 = 54, only 3 bytes remain after header (< 4-byte palette entry)
            let short_pal = make_bmp(40, 1, 1, 8, 50, &[1, 2, 3]);
            assert_eq!(
                bmp_encode(
                    short_pal.as_ptr(),
                    short_pal.len(),
                    &raw mut img,
                    &raw mut warn,
                    name
                ),
                -1
            );
            image_free(&raw mut img);

            // 24-bit BMP with out-of-bounds header size
            let bad24 = make_bmp(0x100_0000, 1, 1, 24, 54, &[0u8; 10]);
            assert_eq!(
                bmp_encode(bad24.as_ptr(), bad24.len(), &raw mut img, &raw mut warn, name),
                -1
            );
            image_free(&raw mut img);

            // i32::MIN height must not overflow on negation
            let min_h = make_bmp(40, 1, i32::MIN, 24, 54, &[0u8; 10]);
            assert_eq!(
                bmp_encode(min_h.as_ptr(), min_h.len(), &raw mut img, &raw mut warn, name),
                -1
            );
            image_free(&raw mut img);

            // Valid entry 0 at [54..58), truncated entry 1 at [58..61), pixel at off=57 selects 1
            let trunc_entry = make_bmp(40, 1, 1, 8, 57, &[10, 20, 30, 1, 0, 0, 0]);
            assert_eq!(trunc_entry.len(), 61);
            assert_eq!(
                bmp_encode(
                    trunc_entry.as_ptr(),
                    trunc_entry.len(),
                    &raw mut img,
                    &raw mut warn,
                    name
                ),
                0
            );
            image_free(&raw mut img);
            pbuf_free(&raw mut warn);
        }
    }

    #[test]
    fn png_encode_rejects_truncated_giant_png_before_allocating() {
        unsafe {
            let mut data = Vec::new();
            data.extend_from_slice(b"\x89PNG\r\n\x1a\n");
            let ihdr: [u8; 13] = [
                0, 0, 0x75, 0x30, // width = 30000
                0, 0, 0x75, 0x30, // height = 30000
                8, 6, 0, 0, 0, // 8-bit RGBA, non-interlaced
            ];
            data.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
            data.extend_from_slice(b"IHDR");
            data.extend_from_slice(&ihdr);
            data.extend_from_slice(&[0; 4]);
            let idat: [u8; 9] = [0x78, 0x9c, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01];
            data.extend_from_slice(&(idat.len() as u32).to_be_bytes());
            data.extend_from_slice(b"IDAT");
            data.extend_from_slice(&idat);
            data.extend_from_slice(&[0; 4]);
            data.extend_from_slice(&0u32.to_be_bytes());
            data.extend_from_slice(b"IEND");
            data.extend_from_slice(&[0; 4]);

            let mut warn = pbuf {
                data: ::core::ptr::null_mut(),
                len: 0,
                cap: 0,
            };
            let mut img: pdf_image = ::core::mem::zeroed();
            let name = b"big8.png\0".as_ptr().cast();
            assert_eq!(
                png_encode(data.as_ptr(), data.len(), &raw mut img, &raw mut warn, name),
                -1
            );
            image_free(&raw mut img);
            pbuf_free(&raw mut warn);
        }
    }

    unsafe fn make_png_chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + payload.len());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(payload);
        let crc = zlib_crc32(&out[4..]);
        out.extend_from_slice(&crc.to_be_bytes());
        out
    }

    unsafe fn zlib_pack(raw: &[u8]) -> Vec<u8> {
        let mut packed = pbuf {
            data: ::core::ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        assert_eq!(pbuf_deflate(&raw mut packed, raw.as_ptr(), raw.len(), 6), 0);
        let out = std::slice::from_raw_parts(packed.data, packed.len).to_vec();
        pbuf_free(&raw mut packed);
        out
    }

    unsafe fn build_rgb8_png(w: u32, h: u32, idat_payload: &[u8], with_iend: bool) -> Vec<u8> {
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&make_png_chunk(b"IHDR", &ihdr));
        png.extend_from_slice(&make_png_chunk(b"IDAT", idat_payload));
        if with_iend {
            png.extend_from_slice(&make_png_chunk(b"IEND", &[]));
        }
        png
    }

    #[test]
    fn png_direct_idat_validates_stream_rows_filters_and_preserves_valid_bytes() {
        unsafe {
            let w: u32 = 80;
            let h: u32 = 80;
            let mut row = Vec::with_capacity(1 + (w as usize) * 3);
            row.push(0);
            for _ in 0..w {
                row.extend_from_slice(&[0xff, 0x00, 0x00]);
            }
            let valid_raw = row.repeat(h as usize);
            let valid_packed = zlib_pack(&valid_raw);

            let run_load = |png: &[u8]| -> (i32, String, Vec<u8>, String) {
                let mut warn = pbuf {
                    data: ::core::ptr::null_mut(),
                    len: 0,
                    cap: 0,
                };
                let mut img: pdf_image = ::core::mem::zeroed();
                let name = b"f.png\0".as_ptr().cast();
                let rc = image_encode(png.as_ptr(), png.len(), name, &raw mut img, &raw mut warn);
                let warn_text = if warn.len > 0 {
                    String::from_utf8_lossy(std::slice::from_raw_parts(warn.data, warn.len))
                        .into_owned()
                } else {
                    String::new()
                };
                let stream_bytes = if img.data.len > 0 {
                    std::slice::from_raw_parts(img.data.data, img.data.len).to_vec()
                } else {
                    Vec::new()
                };
                let dict_text = std::ffi::CStr::from_ptr(img.dict.as_ptr())
                    .to_string_lossy()
                    .into_owned();
                image_free(&raw mut img);
                pbuf_free(&raw mut warn);
                (rc, warn_text, stream_bytes, dict_text)
            };

            // Valid 80x80 RGB PNG succeeds, warns nothing, and reuses original IDAT bytes directly.
            let valid_png = build_rgb8_png(w, h, &valid_packed, true);
            let (rc, warn, bytes, dict) = run_load(&valid_png);
            assert_eq!(rc, 0);
            assert!(warn.is_empty(), "unexpected warning: {warn}");
            assert_eq!(bytes, valid_packed);
            assert!(dict.contains("/Predictor 15"));

            // Truncated zlib stream inside valid IDAT + IEND must be rejected with decode warning.
            let trunc_zlib_png = build_rgb8_png(w, h, &valid_packed[..valid_packed.len() / 2], true);
            let (rc, warn, _, _) = run_load(&trunc_zlib_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");

            // Complete zlib stream containing only 35 of 80 declared rows must be rejected.
            let short_packed = zlib_pack(&row.repeat(35));
            let short_rows_png = build_rgb8_png(w, h, &short_packed, true);
            let (rc, warn, _, _) = run_load(&short_rows_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");

            // Missing IEND (truncated container) must be rejected.
            let no_iend_png = build_rgb8_png(w, h, &valid_packed, false);
            let (rc, warn, _, _) = run_load(&no_iend_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");

            // Invalid row filter byte (> 4) must be rejected.
            let mut bad_filter_raw = valid_raw.clone();
            bad_filter_raw[row.len() * 10] = 5;
            let bad_filter_png = build_rgb8_png(w, h, &zlib_pack(&bad_filter_raw), true);
            let (rc, warn, _, _) = run_load(&bad_filter_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");

            // Extra decoded row (> height * row_bytes) must be rejected.
            let extra_row_png = build_rgb8_png(w, h, &zlib_pack(&row.repeat((h + 1) as usize)), true);
            let (rc, warn, _, _) = run_load(&extra_row_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");

            // Corrupt zlib Adler-32 checksum inside valid IDAT chunk must be rejected.
            let mut bad_adler = valid_packed.clone();
            *bad_adler.last_mut().unwrap() ^= 0xff;
            let bad_adler_png = build_rgb8_png(w, h, &bad_adler, true);
            let (rc, warn, _, _) = run_load(&bad_adler_png);
            assert_eq!(rc, -1);
            assert!(warn.contains("could not decode image: f.png"), "warn={warn}");
        }
    }
}
