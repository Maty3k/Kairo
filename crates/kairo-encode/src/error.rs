// SPDX-License-Identifier: GPL-3.0-or-later
//! What FFmpeg says about an error.

#![cfg(windows)]
#![allow(unsafe_code)]

use std::ffi::CStr;

use ffmpeg_next as ffmpeg;
use ffmpeg_sys_next::{AV_ERROR_MAX_STRING_SIZE, av_strerror};

/// FFmpeg's words for `error`, which name no file. `ffmpeg-next`'s own `Display` says nothing at
/// all for most errors unless its `init` has run.
#[cfg_attr(not(test), expect(dead_code, reason = "M3's PRs 4 and 5 use it"))]
pub(crate) fn text(error: ffmpeg::Error) -> String {
    let mut words = [0; AV_ERROR_MAX_STRING_SIZE];
    // SAFETY: `words` is as long as we say, and FFmpeg ends what it writes there with a zero.
    let words = unsafe {
        av_strerror(error.into(), words.as_mut_ptr(), words.len());
        CStr::from_ptr(words.as_ptr())
    };
    words.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_error_has_its_words() {
        let words = "Invalid data found when processing input";
        assert_eq!(text(ffmpeg::Error::InvalidData), words);
        assert_eq!(text(ffmpeg::Error::Eof), "End of file");
        let errno = ffmpeg::error::EINVAL;
        assert_eq!(text(ffmpeg::Error::Other { errno }), "Invalid argument");
    }
}
