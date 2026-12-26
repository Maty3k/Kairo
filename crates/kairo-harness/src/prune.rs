// SPDX-License-Identifier: GPL-3.0-or-later
//! Pruning old run folders (docs/research/16-verify-testbed/README.md §7.5, §8.3 phase 0): of
//! `run`'s `harness-<stamp>` folders in the logs folder the newest 5 stay, of `probe`'s
//! `probe-<stamp>` and `compare`'s `compare-<stamp>` folders the newest 5 too, and of `corpus`'s
//! `corpus-<stamp>` folders, a corpus's clips and all, the newest 2; the current run's is among
//! them, and the older ones go. Only real folders named like a run of that kind count; a link (a
//! junction reads as one) is never followed or removed, and nothing else in the logs folder is
//! touched. `kairo-devrun` prunes its own job logs.

use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::cli::{valid_compare_id, valid_corpus_id, valid_probe_id, valid_run_id};

/// How many `run` folders stay.
pub const KEEP: usize = 5;

/// How many `corpus` folders stay (README §7.5).
pub const KEEP_CORPUS: usize = 2;

/// How many `probe` folders stay: about 20 MB each for the longest trace.
pub const KEEP_PROBE: usize = 5;

/// How many `compare` folders stay: about 5 MB for each 100 fps of the game's.
pub const KEEP_COMPARE: usize = 5;

/// Which verb's run folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `harness-<stamp>`.
    Run,
    /// `corpus-<stamp>`.
    Corpus,
    /// `probe-<stamp>`.
    Probe,
    /// `compare-<stamp>`.
    Compare,
}

impl Kind {
    /// Whether `name` is a folder of this kind.
    pub fn matches(self, name: &str) -> bool {
        match self {
            Self::Run => valid_run_id(name),
            Self::Corpus => valid_corpus_id(name),
            Self::Probe => valid_probe_id(name),
            Self::Compare => valid_compare_id(name),
        }
    }
}

/// What pruning did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Pruned {
    /// Folders removed.
    pub removed: usize,
    /// Run folders kept.
    pub kept: usize,
    /// Folders that couldn't be removed: counted, never fatal.
    pub failed: usize,
}

/// Of the folders `names`, the ones of `kind` to remove: all but the newest `keep`, by name (the
/// stamp sorts by time).
pub fn select(names: &[String], keep: usize, kind: Kind) -> Vec<String> {
    let mut runs: Vec<&String> = names.iter().filter(|n| kind.matches(n)).collect();
    runs.sort_unstable_by(|a, b| b.cmp(a));
    runs.into_iter().skip(keep).cloned().collect()
}

/// Prunes `logs`, keeping `keep` run folders of `kind`.
pub fn prune(logs: &Path, keep: usize, kind: Kind) -> Pruned {
    let Ok(entries) = fs::read_dir(logs) else {
        return Pruned::default();
    };
    let names: Vec<String> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let kind = e.file_type().ok()?;
            (kind.is_dir() && !kind.is_symlink())
                .then(|| e.file_name().into_string().ok())
                .flatten()
        })
        .collect();
    let old = select(&names, keep, kind);
    let runs = names.iter().filter(|n| kind.matches(n)).count();
    let mut pruned = Pruned {
        kept: runs - old.len(),
        ..Pruned::default()
    };
    for name in old {
        let path = logs.join(&name);
        // Checked again just before: a folder swapped for a link since isn't followed.
        let real = fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_dir() && !m.file_type().is_symlink());
        if real && fs::remove_dir_all(&path).is_ok() {
            pruned.removed += 1;
        } else {
            pruned.failed += 1;
        }
    }
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn the_newest_five_runs_stay() {
        let mut list: Vec<String> = (0..8)
            .map(|n| format!("harness-2026111{}-120000", n))
            .collect();
        list.extend(names(&[
            "harness-displays",
            "harness-20261111-12000x",
            "build-20261111-120000",
            "foo",
        ]));
        assert_eq!(
            select(&list, 5, Kind::Run),
            names(&[
                "harness-20261112-120000",
                "harness-20261111-120000",
                "harness-20261110-120000",
            ])
        );
        assert!(select(&list[..3], 5, Kind::Run).is_empty());
    }

    #[test]
    fn each_verbs_newest_stay_and_the_kinds_never_mix() {
        let mut list: Vec<String> = (0..4)
            .map(|n| format!("corpus-2026112{n}-120000"))
            .collect();
        list.extend((0..6).map(|n| format!("harness-2026112{n}-120000")));
        list.extend((0..7).map(|n| format!("probe-2026122{n}-120000")));
        list.extend((0..6).map(|n| format!("compare-2026122{n}-120000")));
        list.extend(names(&["corpus-displays", "corpus-20261120-12000x"]));
        assert_eq!(
            select(&list, KEEP_CORPUS, Kind::Corpus),
            names(&["corpus-20261121-120000", "corpus-20261120-120000"])
        );
        assert_eq!(
            select(&list, KEEP_PROBE, Kind::Probe),
            names(&["probe-20261221-120000", "probe-20261220-120000"])
        );
        assert_eq!(
            select(&list, KEEP_COMPARE, Kind::Compare),
            names(&["compare-20261220-120000"])
        );
        // run's pruning never counts or removes a corpus or a probe's run, nor theirs another's.
        assert_eq!(
            select(&list, KEEP, Kind::Run),
            names(&["harness-20261120-120000"])
        );
        assert!(Kind::Corpus.matches("corpus-20261124-101500"));
        assert!(!Kind::Corpus.matches("harness-20261124-101500"));
        assert!(Kind::Probe.matches("probe-20261226-201500"));
        assert!(!Kind::Probe.matches("corpus-20261124-101500"));
        assert!(!Kind::Run.matches("corpus-20261124-101500"));
        assert!(Kind::Compare.matches("compare-20261227-201500"));
        assert!(!Kind::Compare.matches("harness-20261227-201500"));
    }

    #[test]
    fn prunes_real_run_folders_only() {
        let dir = std::env::temp_dir().join(format!("kairo-harness-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for n in 0..7 {
            let run = dir.join(format!("harness-2026111{n}-120000"));
            fs::create_dir(&run).unwrap();
            fs::write(run.join("harness.json"), "{}").unwrap();
        }
        fs::create_dir(dir.join("harness-displays")).unwrap();
        fs::write(dir.join("harness-20261101-000000"), "a file, not a run").unwrap();
        // A link named like an old run, to a folder that must survive.
        let precious = dir.join("precious");
        fs::create_dir(&precious).unwrap();
        fs::write(precious.join("keep.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&precious, dir.join("harness-20261100-000000")).unwrap();
        let p = prune(&dir, 5, Kind::Run);
        assert_eq!(
            p,
            Pruned {
                removed: 2,
                kept: 5,
                failed: 0
            }
        );
        assert!(!dir.join("harness-20261110-120000").exists());
        assert!(dir.join("harness-20261112-120000").exists());
        assert!(dir.join("harness-displays").exists());
        assert!(dir.join("harness-20261101-000000").is_file());
        assert!(precious.join("keep.txt").exists());
        // A corpus folder, clips inside, goes by its own count and leaves the runs alone.
        for n in 0..3 {
            let corpus = dir.join(format!("corpus-2026112{n}-120000")).join("corpus");
            fs::create_dir_all(&corpus).unwrap();
            fs::write(corpus.join("good-1080p60.mp4"), "clip").unwrap();
        }
        let p = prune(&dir, KEEP_CORPUS, Kind::Corpus);
        assert_eq!(
            p,
            Pruned {
                removed: 1,
                kept: 2,
                failed: 0
            }
        );
        assert!(!dir.join("corpus-20261120-120000").exists());
        assert!(dir.join("corpus-20261122-120000").exists());
        assert!(dir.join("harness-20261112-120000").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
