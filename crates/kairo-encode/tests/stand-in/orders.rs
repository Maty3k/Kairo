// SPDX-License-Identifier: GPL-3.0-or-later
//! What a test tells the stand-in for AMD's driver (`driver.rs`), and what the stand-in tells the
//! test.
//!
//! Both go through environment variables of the process that they share. FFmpeg loads the stand-in
//! by itself and unloads it after a session, so nothing else lasts from one session to the next.
//!
//! **To use it in a test:** take this file in with `#[path = "…/orders.rs"] mod orders;`, make a
//! [`StandIn`], and open a session with AMD's encoder on Windows' software renderer. Mark the test
//! `#[ignore = "needs the stand-in for AMD's driver (tools/ci/amf_stand_in.py)"]`, and put
//! `stand_in` into its name or its module's: that script starts these tests, and says what another
//! crate than kairo-encode needs.

use std::env;
use std::sync::{Mutex, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Lets kairo-encode take a graphics device without video support, as Windows' software renderer
/// is one (`device` in `src/hw.rs`). [`StandIn::new`] sets it.
const ANY_DEVICE: &str = "KAIRO_AMF_ANY_DEVICE";

// Orders. Each holds until the test takes it back, for every session of the process.

/// The next call of this name hangs, until [`StandIn::let_go`]. It uses the order up, so other
/// sessions go on meanwhile. The names are AMF's: `Init`, `SubmitInput`, `QueryOutput`, `Drain`,
/// `Terminate` and the others in `driver.rs`.
pub const HANGS: &str = "KAIRO_AMF_HANGS";
/// All calls of these names, with a space between two, answer with an error.
pub const REFUSES: &str = "KAIRO_AMF_REFUSES";
/// What a graphics card that is gone refuses. [Unverified] for AMD's own driver.
pub const A_LOST_CARD: &str = "SubmitInput QueryOutput Drain";
/// 1: it takes pictures, but never gives a packet for them.
pub const LEAVES_OUT: &str = "KAIRO_AMF_LEAVES_OUT";
/// How many pictures it keeps to itself before the first packet comes.
pub const KEEPS: &str = "KAIRO_AMF_KEEPS";
/// How many microseconds it needs for a picture. It works on one after the other.
pub const TAKES: &str = "KAIRO_AMF_TAKES";
/// Up to how many microseconds more it needs, another number for each picture.
pub const UNEVEN: &str = "KAIRO_AMF_UNEVEN";
/// How many pictures it has room for. Without an order 16, as AMD's has.
pub const PLACES: &str = "KAIRO_AMF_PLACES";
/// 1: it is an old driver, which can't wait for a packet (`QueryTimeout`), so FFmpeg does.
pub const OLD: &str = "KAIRO_AMF_OLD";

// Reports.

/// How many calls hang now.
pub const HUNG: &str = "KAIRO_AMF_HUNG";
/// How many pictures it has now.
pub const INSIDE: &str = "KAIRO_AMF_INSIDE";
/// How often it had no room for a picture.
pub const FULL: &str = "KAIRO_AMF_FULL";
/// How many of its objects FFmpeg hasn't given back.
pub const ALIVE: &str = "KAIRO_AMF_ALIVE";
/// The address of the graphics device that it got last.
pub const DEVICE: &str = "KAIRO_AMF_DEVICE";
/// The options of the last encoder, in their order, as lines of `name=value`. The line `Init` is
/// where it started.
pub const OPTIONS: &str = "KAIRO_AMF_OPTIONS";

/// 1: no call hangs any more. It stays until the next order to hang, so that a call which has just
/// read the last one comes back too.
const LET_GO: &str = "KAIRO_AMF_LET_GO";

const ALL: [&str; 15] = [
    ANY_DEVICE, HANGS, REFUSES, LEAVES_OUT, KEEPS, TAKES, UNEVEN, PLACES, OLD, HUNG, INSIDE, FULL,
    ALIVE, DEVICE, OPTIONS,
];

/// The stand-in, in the hands of a test. Only one test at a time may have it. Once it goes, calls
/// that hang come back, and orders and reports are forgotten.
pub struct StandIn(());

impl StandIn {
    /// A stand-in that works normally.
    pub fn new() -> StandIn {
        forget();
        set(ANY_DEVICE, "1");
        StandIn(())
    }

    /// Gives an order, in place of an earlier one of that name.
    pub fn tell(&self, order: &str, value: impl ToString) {
        if order == HANGS {
            set(LET_GO, "");
        }
        set(order, &value.to_string());
    }

    /// Takes an order back.
    pub fn take_back(&self, order: &str) {
        set(order, "");
    }

    /// A report that is a number.
    pub fn says(&self, report: &str) -> i64 {
        number(report)
    }

    /// The report [`OPTIONS`].
    pub fn options(&self) -> String {
        get(OPTIONS)
    }

    /// Waits until a call hangs. False if none does within 10 seconds.
    pub fn hangs(&self) -> bool {
        soon(|| number(HUNG) > 0)
    }

    /// Lets all calls that hang come back. False if one hasn't within 10 seconds.
    pub fn let_go(&self) -> bool {
        set(HANGS, "");
        set(LET_GO, "1");
        soon(|| number(HUNG) == 0)
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.let_go();
        forget();
    }
}

fn forget() {
    ALL.iter().for_each(|name| set(name, ""));
}

/// Whether `now` comes true within 10 seconds.
fn soon(now: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while !now() {
        if start.elapsed() > Duration::from_secs(10) {
            return false;
        }
        sleep(Duration::from_millis(2));
    }
    true
}

// What the stand-in does with them.

/// One change at a time, since most need the value from before. The tests only change orders, and
/// the stand-in changes [`HANGS`] only.
static CHANGES: Mutex<()> = Mutex::new(());

/// An order or a report. Empty if there is none.
pub fn get(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

/// An order or a report that is a number, or 0.
pub fn number(name: &str) -> i64 {
    get(name).parse().unwrap_or(0)
}

pub fn set(name: &str, value: &str) {
    // SAFETY: always safe on Windows, whose own lock is around these variables (the function's
    // documentation), and there is no stand-in anywhere else.
    unsafe { env::set_var(name, value) };
}

/// Adds to a report that is a number.
pub fn add(report: &str, by: i64) {
    let _one = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    set(report, &(number(report) + by).to_string());
}

/// Adds a line to a report.
pub fn note(report: &str, line: &str) {
    let _one = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    set(report, &format!("{}{line}\n", get(report)));
}

/// Hangs, if the test has ordered it for this call.
pub fn hang_if_told(call: &str) {
    {
        let _one = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
        if get(HANGS) != call {
            return;
        }
        set(HANGS, "");
    }
    add(HUNG, 1);
    while number(LET_GO) == 0 {
        sleep(Duration::from_millis(2));
    }
    add(HUNG, -1);
}
