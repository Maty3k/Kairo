// SPDX-License-Identifier: GPL-3.0-or-later
//! What a running job changes on the PC: Windows doesn't go to sleep, the screens stay on if the
//! job needs them, and the displays it names are covered in black (the OLED: docs/PLAN.md §3.1).

use kairo_core::job::{Covers, JobFile};
use kairo_window::platform::{CaptureExclusion, Cover, KeepAwake};

/// Holds those changes while a job runs. Dropping it takes them back, the covers first; if
/// `kairo-devrun` dies, Windows takes them back, since the covers are its windows and the request
/// to stay awake is its own.
pub struct Stage {
    _covers: Vec<Cover>,
    _awake: KeepAwake,
}

impl Stage {
    /// Sets the PC up for `job`, and says what became of the displays it names (none if it names
    /// none). An error if one that is active can't be covered; everything is back as it was then.
    pub fn set(job: &JobFile) -> Result<(Self, Option<Covers>), String> {
        let awake = KeepAwake::new(job.keep_screens_on);
        let (covers, count) = cover(&job.cover_displays)?;
        let stage = Self {
            _covers: covers,
            _awake: awake,
        };
        Ok((stage, count))
    }
}

/// Covers the displays with these device paths; one that isn't active is only counted. A device
/// path is a detail of the PC, so no error repeats one.
fn cover(paths: &[String]) -> Result<(Vec<Cover>, Option<Covers>), String> {
    if paths.is_empty() {
        return Ok((Vec::new(), None));
    }
    let displays = kairo_display::targets().map_err(|error| error.to_string())?;
    let mut covers = Vec::new();
    let mut count = Covers::default();
    for path in paths {
        let Some(display) = kairo_display::find_by_path(&displays, path) else {
            count.inactive += 1;
            continue;
        };
        if display.cloned {
            let why = "another display shows the same picture (Duplicate mode), and would be \
                       covered too";
            return Err(why.to_owned());
        }
        // Capture may see the cover. One that hid from capture would look like a cheat's overlay to
        // an anti-cheat, and nothing captures a covered display.
        let cover = Cover::show(display.rect, CaptureExclusion::Off);
        covers.push(cover.map_err(|error| error.to_string())?);
        count.shown += 1;
    }
    Ok((covers, Some(count)))
}
