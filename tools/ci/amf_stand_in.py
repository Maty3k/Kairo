#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Runs the tests of AMD's encoder on a Windows PC without an AMD card, with a stand-in for AMD's
driver (crates/kairo-encode/tests/stand-in/driver.rs says what that is and what it can't show).

    python tools/ci/amf_stand_in.py [crate ...]

builds and runs the tests that have stand_in in their name and are ignored otherwise, of the named
crates or of all in CRATES. It exits 1 if one fails, or if a crate has none. CI's Windows job runs
it after `cargo test --workspace`, and without a name it builds just what that has built already.

FFmpeg looks for the driver, amfrt64.dll, next to the program that runs. So each test program gets a
copy in a new folder, where the stand-in has that name. The folder is deleted afterwards. Everybody
else still finds a PC without AMD's driver.

For tests in another crate: name it in CRATES, and let its [dev-dependencies] turn on kairo-encode's
feature stand-in, without which kairo-encode takes no graphics device that can't encode. How a test
uses the stand-in: crates/kairo-encode/tests/stand-in/orders.rs.
"""

import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CRATES = ['kairo-encode']
# For one test program. A test that waits for a driver for good would never end.
SECONDS = 180


def built(which):
    """What cargo has built: the stand-in, and [(crate's folder, test program)]."""
    command = ['cargo', 'test', '--locked', '--no-run', '--message-format=json', *which]
    lines = subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout.splitlines()
    driver, programs = None, []
    for made in map(json.loads, lines):
        if made['reason'] != 'compiler-artifact':
            continue
        if made['target']['name'] == 'amf-stand-in':
            driver = next(name for name in made['filenames'] if name.endswith('.dll'))
        elif made['profile']['test'] and made['executable']:
            programs.append((Path(made['manifest_path']).parent, Path(made['executable'])))
    return driver, programs


def main(named):
    crates = named or CRATES
    # The stand-in is kairo-encode's.
    which = [f'--package={crate}' for crate in {'kairo-encode', *named}]
    driver, programs = built(which if named else ['--workspace'])
    tested, failed = set(), False
    # Windows may hold on to a program for a moment after its end.
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as place:
        shutil.copy(driver, Path(place, 'amfrt64.dll'))
        for folder, program in programs:
            if folder.name not in crates:
                continue
            command = [shutil.copy(program, place), 'stand_in', '--ignored']
            tests = subprocess.run([*command, '--list'], check=True, stdout=subprocess.PIPE).stdout
            if b': test' not in tests:
                continue
            tested.add(folder.name)
            print(f'{folder.name}: {program.name}', flush=True)
            try:
                done = subprocess.run([*command, '--test-threads=1'], cwd=folder, timeout=SECONDS)
                failed |= done.returncode != 0
            except subprocess.TimeoutExpired:
                print(f'{program.name} was still running after {SECONDS} s')
                failed = True
    for crate in sorted(set(crates) - tested):
        print(f'{crate} has no test with stand_in in its name that is ignored otherwise')
        failed = True
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
