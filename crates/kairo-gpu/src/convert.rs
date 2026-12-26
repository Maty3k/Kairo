// SPDX-License-Identifier: GPL-3.0-or-later
//! The converter: a captured picture, scaled to fit with black bars, as NV12 in BT.709's limited
//! range. Not built yet: docs/milestones/M3.md, PR 3 (HDR: PR 15).

#![cfg(windows)]
#![allow(unsafe_code)]
