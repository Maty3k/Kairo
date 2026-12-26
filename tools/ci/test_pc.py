#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of what tools/mac/pc says of a run, by the jq programs in it.

    python3 tools/ci/test_pc.py
"""

import json
import re
import subprocess
import unittest
from pathlib import Path

PC = (Path(__file__).resolve().parent.parent / 'mac/pc').read_text(encoding='utf-8')


def says(name, document):
    """What pc's jq program `name` makes of `document`."""
    program = re.search(rf"^{name}='\n(.*?)\n'$", PC, re.M | re.S).group(1)
    done = subprocess.run(['/usr/bin/jq', '-r', program], input=json.dumps(document),
                          capture_output=True, text=True, check=True)
    return done.stdout[:-1]


class EncoderUse(unittest.TestCase):
    """The line "programs using a video engine just before", of encoder-usage.ps1's JSON."""

    def check(self, expected, *engines):
        """What pc says when these programs' video engines were this busy, in % on average."""
        video = [{'name': name, 'engtype': 'videocodec', 'avg_pct': busy} for name, busy in engines]
        self.assertEqual(says('JQ_ENCODER_USE', {'kairo_encoder_usage': 1, 'video': video}), expected)

    def test_only_amds_own_programs_are_named(self):
        self.check('AMDRSServ 3.2%', ('AMDRSServ', 3.2))
        self.check('AMDRSServ 3.2%, 1 other', ('AMDRSServ', 3.2), ('player', 40))
        self.check('2 others', ('player', 40), ('browser', 12.5), ('idle', 0.4))

    def test_a_programs_engines_are_added_up(self):
        self.check('AMDRSServ 5.5%, 1 other', ('AMDRSServ', 3.25), ('AMDRSServ', 2.25), ('a', 2), ('a', 3))

    def test_none_takes_a_video_engine_that_idles(self):
        self.check('none', ('dwm', 0), ('AMDRSServ', 1))

    def test_a_list_without_video_engines_is_not_none(self):
        self.check('not measured (Windows listed no video engine)')

    def test_a_sample_that_failed_says_why_on_one_line(self):
        self.assertEqual(says('JQ_ENCODER_USE', {'kairo_encoder_usage': 1, 'error': 'no\ncounters'}),
                         'not measured (no counters)')


if __name__ == '__main__':
    unittest.main()
