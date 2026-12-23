use crate::qr_provider::{Code, Error};
use std::{ffi::c_void, ptr::NonNull};

extern "C" {
    fn sdqr_decode(
        pixels: *const u8,
        length: usize,
        width: i32,
        height: i32,
        answer: *mut *mut c_void,
    ) -> i32;
    fn sdqr_count(answer: *const c_void) -> usize;
    fn sdqr_at(
        answer: *const c_void,
        index: usize,
        valid: *mut u8,
        bytes: *mut *const u8,
        length: *mut usize,
    ) -> i32;
    fn sdqr_text(
        answer: *mut c_void,
        index: usize,
        valid: *mut u8,
        bytes: *mut *const u8,
        length: *mut usize,
    ) -> i32;
    fn sdqr_free(answer: *mut c_void);
}

struct Answer(NonNull<c_void>);
impl Drop for Answer {
    fn drop(&mut self) {
        // SAFETY: this is the sole owner of a successful sdqr_decode result.
        unsafe { sdqr_free(self.0.as_ptr()) }
    }
}

pub(crate) fn dimensions(width: usize, height: usize) -> Result<(i32, i32, usize), Error> {
    let count = width.checked_mul(height).ok_or(Error::Dimensions)?;
    // Actual ZXing int representation, including HybridBinarizer's +7 rounding.
    if width == 0
        || height == 0
        || width > (i32::MAX - 7) as usize
        || height > (i32::MAX - 7) as usize
        || count > i32::MAX as usize
    {
        return Err(Error::Dimensions);
    }
    Ok((width as i32, height as i32, count))
}

fn status(code: i32) -> Result<(), Error> {
    match code {
        0 => Ok(()),
        1 => Err(Error::Dimensions),
        2 => Err(Error::NoMemory),
        _ => Err(Error::Decoder),
    }
}

pub(crate) fn decode(width: usize, height: usize, pixels: &[u8]) -> Result<Vec<Code>, Error> {
    let (width, height, count) = dimensions(width, height)?;
    if pixels.len() != count {
        return Err(Error::Dimensions);
    }
    let mut raw = std::ptr::null_mut();
    // SAFETY: dimensions/product and readable slice length are checked. The
    // shim borrows pixels only during this call, catches all C++ exceptions,
    // and writes either null or one heap-owned immutable result container.
    status(unsafe { sdqr_decode(pixels.as_ptr(), pixels.len(), width, height, &mut raw) })?;
    let answer = Answer(NonNull::new(raw).ok_or(Error::Decoder)?);
    // SAFETY: answer owns the live container, and count neither mutates it nor throws.
    let count = unsafe { sdqr_count(answer.0.as_ptr()) };
    let mut codes = Vec::new();
    codes
        .try_reserve_exact(count)
        .map_err(|_| Error::NoMemory)?;
    for index in 0..count {
        let mut valid = 0;
        let mut bytes = std::ptr::null();
        let mut length = 0;
        // SAFETY: outputs are initialized Rust locals; index is within the
        // live immutable container. The view lasts until answer is dropped.
        status(unsafe {
            sdqr_at(
                answer.0.as_ptr(),
                index,
                &mut valid,
                &mut bytes,
                &mut length,
            )
        })?;
        if valid == 0 {
            codes.push(Code::Unreadable);
            continue;
        }
        if valid != 1 {
            return Err(Error::Decoder);
        }
        // SAFETY: the shim promises a contiguous byte view of length bytes
        // owned by answer, which stays untouched until the next call below.
        let code = match text_of(unsafe { view(bytes, length) }?)? {
            Some(text) => Code::Text(text),
            None => written_otherwise(&answer, index)?,
        };
        codes.push(code);
    }
    Ok(codes)
}

/// The bytes the shim gave out, whose null/length representation is checked.
///
/// # Safety
/// A view that is not null holds `length` readable bytes for as long as the caller uses the slice.
unsafe fn view<'a>(bytes: *const u8, length: usize) -> Result<&'a [u8], Error> {
    if length == 0 {
        return Ok(&[]);
    }
    if length > isize::MAX as usize || bytes.is_null() {
        return Err(Error::Decoder);
    }
    // SAFETY: as the caller promises.
    Ok(unsafe { std::slice::from_raw_parts(bytes, length) })
}

fn text_of(payload: &[u8]) -> Result<Option<String>, Error> {
    let Ok(text) = std::str::from_utf8(payload) else {
        return Ok(None);
    };
    let mut owned = String::new();
    owned
        .try_reserve_exact(text.len())
        .map_err(|_| Error::NoMemory)?;
    owned.push_str(text);
    Ok(Some(owned))
}

/// A code whose bytes are not UTF-8, read in the character set it is written in. One that holds no
/// text is unreadable.
fn written_otherwise(answer: &Answer, index: usize) -> Result<Code, Error> {
    let mut valid = 0;
    let mut bytes = std::ptr::null();
    let mut length = 0;
    // SAFETY: outputs are initialized Rust locals and index is within the live
    // container, which no view of is held while this call changes its text.
    status(unsafe {
        sdqr_text(
            answer.0.as_ptr(),
            index,
            &mut valid,
            &mut bytes,
            &mut length,
        )
    })?;
    if valid == 0 {
        return Ok(Code::Unreadable);
    }
    // SAFETY: the view lasts until the next sdqr_text, which comes after this one is copied.
    let text = text_of(unsafe { view(bytes, length) }?)?;
    Ok(text.map_or(Code::Unreadable, Code::Text))
}
