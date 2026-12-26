// SPDX-License-Identifier: GPL-3.0-or-later
//! The picture's encoder: H.264 through FFmpeg, with AMD's encoder or Windows' own.
//! Not built yet: docs/milestones/M3.md, PR 4.

#![cfg(windows)]
#![allow(unsafe_code)]
