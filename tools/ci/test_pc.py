#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of tools/mac/pc: what it says of a run, by the jq programs in it, and pc harness engine, build and
cli from start to end, with a stand-in for the PC.

    python3 tools/ci/test_pc.py
"""

import base64
import json
import re
import shutil
import subprocess
import unittest
from pathlib import Path

import test_compare  # as a module: its tests aren't this file's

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


# Made-up device paths.
MAIN, OLED = ('\\\\?\\DISPLAY#TST000%d#1&2&3&UID%d#{0}' % (n, n) for n in (1, 2))
# What pc reads of the engine's harness.json; a test in crates/kairo-harness/src/engine.rs holds these names.
PASSED = ('GATE PASSED; 20 saves, one every 20 s: 20 of 20 clips pass (20 needed), 19 of 20 were ready less than 1 s '
          'after the press (19 needed)')
REPORT = {'kairo_harness': 1, 'verb': 'engine', 'exit_code': 0, 'reason': 'every save was judged', 'verdict': 'pass',
          'result': PASSED}
MICROPHONE = "the owner's microphone is recorded with every clip; the clips stay on the PC"


class Engine(test_compare.StandIn):
    def setUp(self):
        super().setUp()
        (self.root / '.dogfood/pc').mkdir(parents=True)
        (self.root / '.dogfood/pc/monitors.json').write_text(json.dumps(
            {'kairo_monitors': 1, 'aliases': {'180hz': MAIN, 'oled': OLED, 'black': OLED.lower()}}))
        self.report()

    def report(self, *logs, **changes):
        """The PC has this report, and the logs with these names."""
        report = {'harness_json': {**REPORT, **changes}}
        logs = {name.replace('.', '_'): {'the text of': name} for name in logs}
        self.plan['harness-fetch'] = [[test_compare.kv(result_exit='0', result_reason='exited', **report), 0],
                                      [test_compare.kv(**report, **logs), 0]]

    def engine(self, *args):
        """With the owner's yes."""
        return self.pc('harness', 'engine', '--microphone-agreed', *args)

    def forget(self):
        """This Mac has started no run yet."""
        for folder in ('harness', 'jobs'):
            shutil.rmtree(self.root / '.dogfood' / folder)

    def test_what_it_refuses_never_reaches_the_pc(self):
        for args, why in (
                (['--saves', '0'], '--saves takes 1 to 20'),
                (['--saves', '21'], '--saves takes 1 to 20'),
                (['--saves', '010'], '--saves takes 1 to 20'),
                (['--every', '4'], '--every takes 5 to 60'),
                (['--every', '61'], '--every takes 5 to 60'),
                (['--every'], '--every needs a value'),
                (['--monitor', 'DISPLAY1'], '--monitor takes an alias'),
                (['--monitor', 'tv'], 'no alias tv'),
                (['--monitor', 'oled'], 'the OLED shows moving content only'),
                (['--monitor', 'black'], 'black names the same display as oled'),
                (['--length', '30'], 'unknown argument --length'),
                (['--encoder', 'mf'], "kairo-engine's own go after --"),
                (['--', '--encoder', 'x264'], 'only --encoder amf|mf'),
                (['--', '--window', '1'], 'only --encoder amf|mf'),
                (['--', '--device', 'monitor', '--device', 'software'], '--device given twice'),
                (['--', '--frames'], '--frames needs a value')):
            with self.subTest(args=args):
                code, said, calls = self.engine(*args)
                self.assertEqual((code, calls), (2, []), said)
                self.assertIn(why, said)
                self.assertFalse((self.root / '.dogfood/jobs').exists())

    def test_without_the_owners_yes_nothing_reaches_the_pc(self):
        for args in ([], ['--saves', '20', '--force'], ['--', '--encoder', 'mf']):
            with self.subTest(args=args):
                code, said, calls = self.pc('harness', 'engine', *args)
                self.assertEqual((code, calls), (2, []), said)
                self.assertIn('--microphone-agreed is required, and only the owner can say it', said)
                self.assertIn('every clip has the microphone, none leaves the PC, and each is deleted', said)
                self.assertFalse((self.root / '.dogfood/jobs').exists())

    def test_the_gate_from_start_to_verdict(self):
        code, said, calls = self.engine('--saves', '20')
        self.assertEqual(code, 0, said)
        self.assertEqual(said.splitlines()[-1], PASSED)
        self.assertEqual([c[0] for c in calls], ['harness-pre', 'run', 'harness-events', 'harness-fetch'])
        id = 'engine-' + self.kept().name
        run = calls[1][1]
        self.assertEqual((run['Force'], run['FullscreenRefuses'], run['Wait']), ('$false', '$true', '3380'))
        job = json.loads(base64.b64decode(run['JobB64'].strip("'")))
        self.assertEqual(job, {
            'id': id,
            'cmd': ['C:\\kairo\\bin\\current\\kairo-harness.exe', 'engine', '--run-id', id, '--monitor', MAIN,
                    '--saves', '20', '--every', '20', '--microphone-agreed'],
            # 20 saves in 30 s each at most, 2 minutes to judge each, and the rest.
            'cwd': 'C:\\kairo\\logs', 'max_seconds': 3350, 'abort_on_input': True, 'window': 'hidden',
            'keep_screens_on': True, 'cover_displays': [OLED]})
        self.assertEqual((calls[3][1]['Id'], calls[3][1]['Files']), ("'%s'" % id, "@('harness.json')"))
        # Said before the job starts, and no screen's path with it.
        self.assertLess(said.index(MICROPHONE), said.index('programs using a video engine'))
        self.assertNotIn('not the gate', said)
        self.assertNotIn('TST000', said)
        self.assertEqual({p.name for p in self.kept().iterdir()}, {'pre.json', 'encoder-use.json', 'harness.json'})
        self.forget()
        self.assertNotIn('not the gate', self.engine('--saves', '20', '--every', '29')[1])

    def test_any_other_run_says_that_it_is_not_the_gate(self):
        for args, seconds, own in (
                ([], 367, []),
                # A press comes a little late, so half of these clips miss the save before them.
                (['--saves', '20', '--every', '30'], 3350, []),
                (['--saves', '20', '--every', '31'], 3370, []),
                (['--saves', '20', '--', '--encoder', 'mf', '--device', 'software'], 3350,
                 ['--', '--encoder', 'mf', '--device', 'software'])):
            with self.subTest(args=args):
                code, said, calls = self.engine(*args)
                self.assertEqual(code, 0, said)
                self.assertIn('this is not the gate, which takes --saves 20', said)
                self.assertIn(MICROPHONE, said)
                job = json.loads(base64.b64decode(calls[1][1]['JobB64'].strip("'")))
                self.assertEqual((job['max_seconds'], job['cmd'][11:]), (seconds, own))
                self.forget()

    def test_only_a_run_that_passed_exits_with_0_and_the_others_leave_their_logs(self):
        failed = 'GATE FAILED by the clips; 20 saves, one every 20 s: 19 of 20 clips pass (20 needed)'
        for changes, last in (
                ({'verdict': 'fail', 'result': failed}, [failed]),
                ({'verdict': 'not_judged', 'result': 'GATE NOT JUDGED', 'exit_code': 1, 'reason': 'the testbed ended'},
                 ['harness: the testbed ended', 'GATE NOT JUDGED']),
                # It passed, but something of it stayed on the PC.
                ({'exit_code': 1, 'reason': "clips can't be deleted"}, ["harness: clips can't be deleted", PASSED])):
            with self.subTest(changes=changes):
                logs = ['engine.err', 'testbed.log', 'verify-07.json', 'verify-20.err']
                self.report(*logs, **changes)
                code, said, calls = self.engine('--saves', '20')
                self.assertEqual((code, said.splitlines()[-len(last):]), (1, last), said)
                self.assertEqual((calls[-1][0], calls[-1][1]['Logs']), ('harness-fetch', '$true'))
                kept = {p.name for p in self.kept().iterdir()}
                self.assertEqual(kept, {'pre.json', 'encoder-use.json', 'harness.json', *logs})
                # Later, by hand.
                self.plan.update({'logs': [[[], 0]], 'harness-fetch': [self.plan['harness-fetch'][1]]})
                (self.kept() / 'engine.err').unlink()
                code, said, calls = self.pc('logs', 'engine-' + self.kept().name)
                self.assertEqual((code, [c[0] for c in calls]), (0, ['logs', 'harness-fetch']), said)
                self.assertTrue((self.kept() / 'engine.err').is_file())
                self.forget()

    def test_a_run_without_a_report_failed(self):
        self.plan['harness-fetch'] = [[test_compare.kv(result_exit='101', result_reason='exited'), 0]]
        code, said, calls = self.engine()
        self.assertEqual((code, calls[-1][1]['Logs']), (1, '$true'), said)
        self.assertIn("the harness didn't finish (job exit 101, exited)", said)
        # Stopped by kairo-devrun: only the logs are asked for.
        self.forget()
        self.plan['run'][0][1] = 6
        code, said, calls = self.engine()
        self.assertEqual((code, [c[0] for c in calls][-2:]), (6, ['harness-events', 'harness-fetch']), said)

    def test_a_reset_of_the_display_driver_blocks_the_next_run(self):
        self.plan['harness-events'] = [[[], 7]]
        self.assertEqual(self.engine()[0], 7)
        code, said, calls = self.engine()
        self.assertEqual((code, calls), (7, []), said)
        self.assertIn('during engine-' + self.kept().name, said)


class Build(test_compare.StandIn):
    """pc build: a new PC's first build goes another way, so only its own flag may ask for it."""

    def test_only_first_asks_for_a_first_build(self):
        self.plan['build'] = [[[], 0]]
        for args, first, force, packages in (
                ([], '$false', '$false', '@()'),
                (['-p', 'kairo-devrun', '--force'], '$false', '$true', "@('kairo-devrun')"),
                (['--first', '--force'], '$true', '$true', '@()')):
            with self.subTest(args=args):
                code, said, calls = self.pc('build', *args)
                sent = calls[0][1]
                self.assertEqual((code, sent['First'], sent['Force'], sent['Packages']), (0, first, force, packages), said)

    def test_a_first_build_takes_no_package(self):
        code, said, calls = self.pc('build', '--first', '-p', 'kairo-engine')
        self.assertEqual((code, calls), (2, []), said)
        self.assertIn('it takes no -p', said)


class Cli(test_compare.StandIn):
    """pc cli: what it hands to kairo-cli."""

    def test_each_command_with_its_own_options(self):
        self.plan['cli'] = [[['{"ok": true}'], 0]]
        for args, sent in (
                (['ping'], "@('ping')"),
                (['keys', '--pipe', 'kairo-test'], "@('keys','--pipe','kairo-test')"),
                (['status'], "@('status')"),
                (['save', '--length', '300'], "@('save','--length','300')"),
                (['--force', '--length', '1', 'save'], "@('save','--length','1')"),
                (['shutdown'], "@('shutdown')")):
            with self.subTest(args=args):
                code, said, calls = self.pc('cli', *args)
                self.assertEqual((code, calls[0][1]['CliArgs']), (0, sent), said)
                self.assertEqual(calls[0][1]['Force'], '$true' if '--force' in args else '$false')

    def test_what_it_refuses_never_reaches_the_pc(self):
        for args, why in (
                ([], 'name a command'),
                (['--length', '30'], 'name a command'),
                (['save'], 'save needs --length'),
                (['save', '--length', '0'], '--length takes 1 to 300'),
                (['save', '--length', '301'], '--length takes 1 to 300'),
                (['save', '--length', '030'], '--length takes 1 to 300'),
                (['save', '--length', '30', '--pipe', 'kairo-test'], '--pipe goes with ping and keys'),
                (['status', '--pipe', 'kairo-test'], '--pipe goes with ping and keys'),
                (['ping', '--length', '30'], '--length with save'),
                (['status', 'shutdown'], 'name one command'),
                (['stop'], 'unknown argument stop')):
            with self.subTest(args=args):
                code, said, calls = self.pc('cli', *args)
                self.assertEqual((code, calls), (2, []), said)
                self.assertIn(why, said)


if __name__ == '__main__':
    unittest.main()
