// SPDX-License-Identifier: GPL-3.0-or-later
//! Is a written file the clip that it should be? `kairo-verify` reads its index and the start of
//! each picture, and decodes nothing.

use kairo_verify::checks::Status;
use kairo_verify::mp4::Source;
use kairo_verify::profile::{Layout, Length, Plan, PlanError, Profile, engine_roles};
use kairo_verify::report::Report;

use super::file::Unfinished;
use crate::sound::TRACKS;

/// What a good file must pass (docs/PLAN.md §2.2, step 4 of the save flow): the boxes, the index in
/// front, the tracks, a clip that starts on a keyframe, and every picture that was given to it.
///
/// `kairo-verify` has more checks, which look at what the encoder made: the profile, the colours, an
/// even rate. Those are for the harness. Another file from the same packets would be no better, and
/// the player would lose a clip that plays.
const MUST: [&str; 5] = [
    "container.structure",
    "container.faststart",
    "tracks.layout",
    "video.idr_start",
    "duration",
];
/// This check looks at the encoder's settings, but it also says where a picture isn't where the
/// index says ("sample 7: ..."). That is what a file looks like whose index wasn't moved right.
const PICTURES: (&str, &str) = ("video.params", "sample ");
/// How `kairo-verify` says that the disk didn't give it the file. That is no word about the clip.
const UNREAD: &str = "unreadable: ";

/// Checks `file`, which should have `pictures` pictures and this version's sound tracks.
///
/// Without that number, for a file that an engine left behind, this still proves that the file was
/// written to its end: FFmpeg writes the index last, from all the pictures it was given, and here
/// the index is whole and every picture begins where it says. It doesn't prove that all of it got to
/// the disk before the power went. A piece that is missing is found if a picture begins in it.
pub(super) fn check(file: &mut dyn Source, pictures: Option<usize>) -> Result<(), Unfinished> {
    let plan = plan(pictures).map_err(|e| Unfinished::Held(e.to_string()))?;
    judge(&kairo_verify::check(file, "clip", &plan))
}

fn plan(pictures: Option<usize>) -> Result<Plan, PlanError> {
    let mut plan = Plan::new(Profile::Engine, false, None)?;
    // It would want 30 seconds.
    plan.length = pictures.map_or(Length::Any, |pictures| Length::Frames {
        expected: pictures as u64,
        tolerance: 0,
        source: "the pictures given to the file",
    });
    // Another version of Kairo may have left the file behind, and have other tracks.
    plan.layout = pictures.map_or(Layout::Engine, |_| {
        Layout::Exact(engine_roles().into_iter().take(TRACKS.len()).collect())
    });
    Ok(plan)
}

fn judge(report: &Report) -> Result<(), Unfinished> {
    let bad = |what: String| Err(Unfinished::Bad(what));
    match &report.error {
        Some(e) if e.starts_with(UNREAD) => return Err(Unfinished::Held(e.clone())),
        Some(e) => return bad(e.clone()),
        None => {}
    }
    let find = |id: &str| report.checks.iter().find(|check| check.id == id);
    for id in MUST {
        match find(id) {
            Some(check) if matches!(check.status, Status::Pass | Status::Warn) => {}
            Some(check) => return bad(format!("{id}: {}", check.detail)),
            None => return bad(format!("there is no check {id}")),
        }
    }
    let (id, begins) = PICTURES;
    let events = find(id).into_iter().flat_map(|check| &check.events);
    match events.into_iter().find(|event| event.starts_with(begins)) {
        Some(broken) => bad(format!("{id}: {broken}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use kairo_verify::profile::{Mode, STRUCTURE_CHECKS, mode};

    use super::*;

    /// Their names are in another crate. `real_tests` has a good file and broken ones.
    #[test]
    fn the_checks_exist_and_count() {
        for id in MUST.iter().chain([&PICTURES.0]) {
            assert!(STRUCTURE_CHECKS.contains(id), "{id}");
            assert_eq!(mode(Profile::Engine, id), Mode::Required, "{id}");
        }
    }

    #[test]
    fn nothing_is_asked_of_a_file_that_was_left_behind_but_that_it_is_whole() {
        let known = plan(Some(7)).unwrap();
        assert!(matches!(known.length, Length::Frames { expected: 7, .. }));
        assert_eq!(known.layout, Layout::Exact(engine_roles()[..3].to_vec()));
        let left = plan(None).unwrap();
        assert_eq!((left.length, left.layout), (Length::Any, Layout::Engine));
    }

    #[test]
    fn what_is_no_clip_is_bad_and_what_cannot_be_read_is_not() {
        for bytes in [&b""[..], b"no clip"] {
            let found = check(&mut &bytes[..], None);
            assert!(matches!(found, Err(Unfinished::Bad(_))), "{found:?}");
        }

        struct Refuses;
        impl Source for Refuses {
            fn size(&mut self) -> io::Result<u64> {
                Ok(1_000)
            }

            fn read_at(&mut self, _: u64, _: &mut [u8]) -> io::Result<()> {
                Err(io::ErrorKind::PermissionDenied.into())
            }
        }
        let found = check(&mut Refuses, None);
        assert!(matches!(found, Err(Unfinished::Held(_))), "{found:?}");
    }
}
