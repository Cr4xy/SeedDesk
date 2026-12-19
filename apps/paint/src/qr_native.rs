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
        if valid != 1 || length > isize::MAX as usize || (length != 0 && bytes.is_null()) {
            return Err(Error::Decoder);
        }
        let payload = if length == 0 {
            &[]
        } else {
            // SAFETY: the shim promises a contiguous byte view of length
            // bytes owned by answer. Null/length representation are checked.
            unsafe { std::slice::from_raw_parts(bytes, length) }
        };
        let code = match std::str::from_utf8(payload) {
            Ok(text) => {
                let mut owned = String::new();
                owned
                    .try_reserve_exact(text.len())
                    .map_err(|_| Error::NoMemory)?;
                owned.push_str(text);
                Code::Text(owned)
            }
            Err(_) => Code::Unreadable,
        };
        codes.push(code);
    }
    Ok(codes)
}
