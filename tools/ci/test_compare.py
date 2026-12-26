#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Tests of the Mac's half of pc harness compare (docs/research/17-loadgen-bench/README.md section 4.13).

    python3 tools/ci/test_compare.py

Verdict checks what tools/mac/compare.jq makes of a comparison's numbers: each case changes one thing in
a comparison that went well. Pc runs a copy of tools/mac/pc with a stand-in for ssh, which answers as
the PC's scripts do. Both start from crates/kairo-harness/tests/compare-report.json, which a test in
compare.rs holds to be exactly what the harness writes.
"""

import base64
import copy
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
REPORT = json.loads((ROOT / 'crates/kairo-harness/tests/compare-report.json').read_text())
# This report's notes are tested on their own.
REPORT['scene']['hdr'] = False
FLIP, COPY = 'Hardware: Independent Flip', 'Composed: Copy with GPU GDI'
OVERLAY = 'Hardware Composed: Independent Flip'
# A program whose video engine idles, as encoder-usage.ps1 lists it.
IDLE = {'name': 'dwm', 'engtype': 'videocodec', 'avg_pct': 0}

# Frame rates by the runs' places, in the order A B B A A B: 2.5%, 2% and 2.5% lost. The report's screen
# has 179.96 Hz.
ALONE = {1: 200.0, 4: 201.0, 5: 199.0}
RECORDED = {2: 195.0, 3: 197.0, 6: 194.0}


def pm_stats(fps, **other):
    """pm-stats' line for a run of 60 s at `fps`, with the graphics card busy for 97% of it."""
    frames = round(60 * fps)
    return {'pm_stats': 1, 'frames': frames, 'avg_fps': fps, 'low1_fps': round(fps * 0.8, 2),
            'gpu_busy_ms': round(970 / fps, 3), 'present_modes': {FLIP: frames},
            'frame_types': {'Application': frames}, 'long_frames': 0, 'duration_s': 60.0,
            'swapchains': 1, 'bad_rows': 0, **other}


def ab_stats(a, b):
    """ab-stats' line for these pairs (its formulas, and its t for three pairs)."""
    losses = [100 * (x - y) / x for x, y in zip(a, b)]
    mean = sum(losses) / 3
    half = 4.3027 * (sum((x - mean) ** 2 for x in losses) / 2) ** 0.5 / 3 ** 0.5
    return {'ab_stats': 1, 'mode': 'ab', 'n': 3, 'loss_pct': mean, 'ci_lo': mean - half, 'ci_hi': mean + half}


class Comparison:
    """A comparison that went well, to change one thing in."""

    def __init__(self, fps=None):
        self.report = copy.deepcopy(REPORT)
        self.fps = {**ALONE, **RECORDED, **(fps or {})}
        self.stats = {n: pm_stats(fps) for n, fps in self.fps.items()}

    def run(self, n):
        """The measured run at place `n`."""
        return next(r for r in self.report['runs'] if r['n'] == n and r['outcome'] == 'ok')

    def document(self):
        """What remote/harness-compare.ps1 sends."""
        runs = [{'run': self.run(n)['files'], 'stats': s if 'pm_stats' in s else None, 'error': s.get('error'), 'warnings': []}
                for n, s in sorted(self.stats.items())]
        document = {'kairo_compare_stats': 1, 'runs': runs, 'ab': None, 'low1_loss_pct': None, 'error': None}
        if all(r['stats'] for r in runs) and len(runs) == 6:
            sides = [[self.stats[pair[side]] for pair in self.report['plan']['pairs']] for side in (0, 1)]
            document['ab'] = ab_stats(*[[s['avg_fps'] for s in side] for side in sides])
            document['low1_loss_pct'] = ab_stats(*[[s['low1_fps'] for s in side] for side in sides])['loss_pct']
        return document

    def judge(self, stats=None):
        """compare.jq's exit code and lines. `stats`: the text of stats.json, if not this comparison's."""
        with tempfile.TemporaryDirectory() as folder:
            report, numbers = Path(folder, 'harness.json'), Path(folder, 'stats.json')
            report.write_text(json.dumps(self.report))
            numbers.write_text(json.dumps(self.document()) if stats is None else stats)
            done = subprocess.run(['jq', '--slurpfile', 'stats', numbers, '-f', ROOT / 'tools/mac/compare.jq', report],
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if done.returncode:
            raise AssertionError(done.stderr)
        verdict = json.loads(done.stdout)
        return verdict['code'], verdict['lines']


class Verdict(unittest.TestCase):
    def assert_unjudged(self, comparison, why, stats=None):
        """It can't be judged, for this reason and no other."""
        code, lines = comparison.judge(stats)
        self.assertEqual((code, [line for line in lines if line.startswith('also: ')]), (3, []), lines)
        self.assertTrue(lines[-1].startswith("VERDICT: can't be judged: "), lines[-1])
        self.assertIn(why, lines[-1])

    def test_a_small_loss_is_fine(self):
        code, lines = Comparison().judge()
        self.assertEqual(code, 0, lines)
        self.assertEqual(lines[0], 'run 1 without  200.00  fps  1% low 160.00   card busy 97%   ' + FLIP)
        self.assertEqual(lines[1], 'run 2 with     195.00  fps  1% low 156.00   card busy 97%   ' + FLIP)
        self.assertEqual([line.split()[1] for line in lines[:6]], list('123456'))
        self.assertEqual(lines[6], 'loss of each pair: 1-2 2.50%, 4-3 1.99%, 5-6 2.51%')
        self.assertTrue(lines[7].startswith('recording costs 2.33% of the average frame rate, and 2.33% of the 1% lows. '
                                            "Three pairs can show a large loss, but they can't prove a small one"), lines[7])
        self.assertEqual(lines[8], 'present mode: the same without and with recording')
        self.assertEqual(lines[9], "the recordings got 60.00, 60.00, 60.00 new pictures a second: Windows delivered 27360, of "
                                   "which 13680 weren't needed, and 0 of the 13680 encoded are repeats")
        self.assertEqual(lines[-1], 'VERDICT: at most 5%: fine for a quick look')

    def test_a_large_loss_is_too_much(self):
        code, lines = Comparison({2: 180.0, 3: 181.0, 6: 179.0}).judge()
        self.assertEqual(code, 1, lines)
        self.assertTrue(lines[-1].startswith('VERDICT: more than 5%: too much. Next, the other --target (this was the window)'))

    def test_the_limit_itself_is_fine_and_a_hair_more_is_not(self):
        same = {n: 200.0 for n in ALONE}
        self.assertEqual(Comparison({**same, **{n: 190.0 for n in RECORDED}}).judge()[0], 0)
        self.assertEqual(Comparison({**same, **{n: 189.9 for n in RECORDED}}).judge()[0], 1)

    def test_a_game_that_runs_faster_while_it_is_recorded_loses_nothing(self):
        code, lines = Comparison({2: 202.0, 3: 203.0, 6: 201.0}).judge()
        self.assertEqual(code, 0)
        self.assertIn('loss of each pair: 1-2 -1.00%, 4-3 -1.00%, 5-6 -1.01%', lines)

    # A game that was held back: recording can use what it leaves free.

    def test_a_card_that_waits_means_a_cap(self):
        for n in ALONE:
            with self.subTest(run=n):
                capped = Comparison()
                capped.stats[n]['gpu_busy_ms'] = 890 / capped.fps[n]
                self.assert_unjudged(capped, 'the graphics card was busy only 89.0')
        # 90% is enough, and while the game is recorded the card has other work too.
        fine = Comparison()
        fine.stats[1]['gpu_busy_ms'] = 900.1 / 200
        fine.stats[2]['gpu_busy_ms'] = 700 / 195
        self.assertEqual(fine.judge()[0], 0)

    def test_a_card_that_nobody_can_read_hides_a_cap(self):
        for unknown in (None, 0):
            blind = Comparison()
            blind.stats[4]['gpu_busy_ms'] = unknown
            self.assert_unjudged(blind, "couldn't tell how busy the graphics card was")

    def test_a_game_at_the_refresh_rate_is_capped(self):
        at_refresh = Comparison()
        at_refresh.report['scene']['refresh_mhz'] = 202_500  # run 4's 201 fps is within 1% of it
        self.assert_unjudged(at_refresh, "the screen's refresh rate, 202.50 Hz")
        beside = Comparison()
        beside.report['scene']['refresh_mhz'] = 203_500
        self.assertEqual(beside.judge()[0], 0)
        unknown = Comparison()
        unknown.report['scene']['refresh_mhz'] = None
        self.assertEqual(unknown.judge()[0], 0)

    def test_the_same_round_number_three_times_is_a_cap(self):
        # Dynamic resolution keeps the card busy at the cap.
        capped = {1: 120.0, 4: 119.9, 5: 120.1, 2: 117.0, 3: 117.1, 6: 116.9}
        self.assert_unjudged(Comparison(capped), 'the game ran at 120 fps in every run')
        self.assertEqual(Comparison({**capped, 4: 120.9}).judge()[0], 0)

    # What was recorded.

    def test_a_capture_that_falls_short_measures_too_little(self):
        for where, key in (('delivery', 'new_per_second'), (None, 'encoded_per_second')):
            with self.subTest(key=key):
                short = Comparison()
                capture = short.run(3)['capture']
                (capture[where] if where else capture)[key] = 56.9
                self.assert_unjudged(short, "run 3's recording got 56.90 new pictures a second, not 60")
                (capture[where] if where else capture)[key] = 57.0
                self.assertEqual(short.judge()[0], 0)
        silent = Comparison()
        silent.run(6)['capture'].update(delivery=None)
        self.assert_unjudged(silent, "run 6's recording got 0.00 new pictures a second")

    def test_a_game_below_60_fps_needs_lower_settings(self):
        slow = Comparison({1: 50.0, 4: 50.1, 5: 49.9, 2: 49.0, 3: 49.1, 6: 48.9})
        slow.run(2)['capture']['delivery']['new_per_second'] = 49.0
        self.assert_unjudged(slow, 'the game itself drew 49.00, so lower its settings')

    # Noise.

    def test_runs_that_differ_too_much_can_not_be_judged(self):
        # Three pairs that lose 2.6% each, but the game alone ran at 200, 195 and 206 fps.
        noisy = {1: 200.0, 4: 195.0, 5: 206.0, 2: 194.8, 3: 189.9, 6: 200.6}
        self.assert_unjudged(Comparison(noisy), 'runs of the same kind differ by 5.49%')
        # Only the recorded ones do.
        self.assert_unjudged(Comparison({2: 191.0, 3: 195.0, 6: 198.0}), 'runs of the same kind differ by 3.60%')

    def test_a_loss_close_to_the_limit_needs_quiet_runs(self):
        near = {**ALONE, 2: 191.0, 3: 192.0, 6: 190.0}  # 4.5% lost, and the runs differ by 1%
        self.assert_unjudged(Comparison(near), 'no further than that from the 5% line')
        quiet = {1: 200.0, 4: 200.2, 5: 199.9, 2: 191.0, 3: 191.2, 6: 190.9}
        self.assertEqual(Comparison(quiet).judge()[0], 0)

    def test_a_loss_smaller_than_the_noise_is_read_as_small(self):
        remark = 'runs of the same kind differ by 1.00%, more than this loss: read it as small, not as an exact number'
        code, lines = Comparison({2: 199.5, 3: 200.5, 6: 198.6}).judge()
        self.assertEqual((code, remark in lines), (0, True), lines)
        self.assertNotIn(remark, Comparison().judge()[1])

    # Runs that can't be used.

    def test_a_run_without_numbers_breaks_its_pair(self):
        broken = Comparison()
        broken.stats[3] = {'error': 'no row for MyGame.exe'}
        self.assert_unjudged(broken, "run 3 can't be used: no row for MyGame.exe")
        code, lines = broken.judge()
        self.assertEqual(lines[2], 'run 3 with     no numbers: no row for MyGame.exe')
        self.assertFalse([line for line in lines if line.startswith(('loss', 'recording costs'))], lines)

    def test_a_recording_that_is_not_whole_or_not_the_games_is_no_measurement(self):
        for change, why in (({'bad_rows': 2}, '2 lines of its recording are broken'),
                            ({'duration_s': 58.9}, 'its recording holds 58.90 s of frames, not 60'),
                            ({'frame_types': {'Application': 5000, 'AMD AFMF': 5000}}, "aren't the game's own (AMD AFMF)")):
            with self.subTest(why=why):
                odd = Comparison()
                odd.stats[5].update(change)
                self.assert_unjudged(odd, "run 5 can't be used: ")
                self.assert_unjudged(odd, why)
        fine = Comparison()
        fine.stats[5]['duration_s'] = 59.1
        self.assertEqual(fine.judge()[0], 0)

    def test_a_job_that_failed_judges_nothing(self):
        failed = Comparison()
        failed.report.update(exit_code=1, reason='the game ended during the comparison')
        failed.report['runs'] = failed.report['runs'][:1]
        failed.stats = {1: failed.stats[1]}
        self.assert_unjudged(failed, "the job didn't finish: the game ended during the comparison")

    def test_a_missing_pair_is_never_passed_over(self):
        gone = Comparison()
        gone.report['runs'].remove(gone.run(4))
        del gone.stats[4]
        self.assert_unjudged(gone, 'a pair of runs is missing')

    def test_no_numbers_at_all_is_no_verdict(self):
        code, lines = Comparison().judge('')
        self.assertEqual(code, 3)
        self.assertIn("run 1 can't be used: its recording wasn't read", lines[-1])

    def test_a_rehearsal_never_gives_a_verdict(self):
        for change in ({'picture': 'test', 'encoder': 'h264_mf'}, {'seconds': 10}):
            rehearsal = Comparison()
            rehearsal.report['request'].update(change)
            for stats in rehearsal.stats.values():
                stats['duration_s'] = rehearsal.report['request']['seconds']
            self.assert_unjudged(rehearsal, 'this was a rehearsal')

    def test_every_doubt_is_listed(self):
        doubtful = Comparison()
        doubtful.stats[1]['gpu_busy_ms'] = 1.0
        doubtful.run(2)['capture']['delivery']['new_per_second'] = 30.0
        code, lines = doubtful.judge()
        self.assertEqual(code, 3)
        self.assertIn('the graphics card was busy only', lines[-1])
        self.assertTrue(lines[-2].startswith("also: run 2's recording got 30.00"), lines)

    # What else it says.

    def test_a_changed_present_mode_is_said(self):
        for a, b, changed in (({FLIP: 100}, {FLIP: 100}, False),
                              ({FLIP: 100}, {COPY: 100}, True),
                              ({FLIP: 100}, {FLIP: 98, COPY: 2}, True),
                              ({FLIP: 98, COPY: 2}, {FLIP: 98, COPY: 2}, False),
                              ({FLIP: 98, COPY: 2}, {FLIP: 90, COPY: 10}, True),
                              ({FLIP: 60, COPY: 40}, {FLIP: 40, COPY: 60}, True),
                              ({FLIP: 980, COPY: 20}, {FLIP: 980, COPY: 5, OVERLAY: 15}, True),
                              ({FLIP: 1000}, {FLIP: 995, COPY: 5}, False)):
            modes = Comparison()
            for n in modes.stats:
                modes.stats[n]['present_modes'] = a if n in ALONE else b
            code, lines = modes.judge()
            said = [line for line in lines if line.startswith('present mode: ')]
            self.assertEqual((code, len(said), 'CHANGED' in said[0]), (0, 1, changed), (a, b, said))

    def test_what_the_owner_and_the_reader_should_know_is_noted(self):
        quiet = Comparison().judge()[1]
        for change, note in ((lambda c: c.report['scene'].update(hdr=True), 'note: that screen is in HDR'),
                             (lambda c: c.run(2)['capture'].update(border=True), 'note: Windows kept its yellow border'),
                             (lambda c: c.report.update(tones=[4, 4]), 'note: no beep could be played')):
            noted = Comparison()
            change(noted)
            code, lines = noted.judge()
            self.assertEqual(code, 0)
            self.assertEqual(len([line for line in lines if line.startswith(note)]), 1, lines)
            self.assertFalse([line for line in quiet if line.startswith(note)])
        # The report's own void run.
        self.assertIn('done again: run 2 (not in front)', quiet)
        hitch = Comparison()
        hitch.stats[2]['long_frames'] = 3
        self.assertTrue(hitch.judge()[1][1].endswith('  frames over 250 ms: 3'))

    def test_nothing_from_the_pc_reaches_the_terminal_as_a_command(self):
        odd = Comparison()
        odd.stats[3] = {'error': 'x\x1b[2Jy\nz'}
        code, lines = odd.judge()
        self.assertFalse([c for line in lines for c in line if ord(c) < 32], lines)


# The PC, for pc: ssh's stand-in. It reads the script that pc sends, notes the verb and its arguments
# in calls.json, and prints what plan.json has for that verb: the next of its answers, the last one again and again.
SSH = '''#!%s
import json, re, sys
from pathlib import Path
here = Path(__file__).parent
sent = sys.stdin.read()
verb = next(p.stem for p in Path(%r).glob('*.ps1') if p.stem != 'lib' and sent.endswith(p.read_text()))
found = re.findall(r"^\\$Pc\\['([^']+)'\\] = (.*)$", sent, re.M)
calls = json.loads((here / 'calls.json').read_text())
number = len([c for c in calls if c[0] == verb])
calls.append([verb, dict(found)])
(here / 'calls.json').write_text(json.dumps(calls))
answers = json.loads((here / 'plan.json').read_text())[verb]
lines, code = answers[min(number, len(answers) - 1)]
if code == 255:
    sys.exit(255)
print('\\n'.join(lines + ['@@KAIRO-EXIT %%d' %% code]))
'''


def kv(**values):
    """KV lines, as remote/lib.ps1 prints them; anything but text goes as Base64 of its JSON."""
    encode = lambda v: v if isinstance(v, str) else base64.b64encode(json.dumps(v).encode()).decode()
    return ['@@KV %s=%s' % (key, encode(value)) for key, value in values.items()]


class StandIn(unittest.TestCase):
    """A copy of tools/mac/pc with a stand-in for ssh. test_pc.py uses it too."""

    def setUp(self):
        self.root = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, self.root)
        for part in ('tools/mac', 'tools/pc', 'crates/kairo-core/src/anti-cheat-games.txt'):
            target = self.root / part
            target.parent.mkdir(parents=True, exist_ok=True)
            (shutil.copytree if (ROOT / part).is_dir() else shutil.copy)(ROOT / part, target)
        script = self.root / 'tools/mac/pc'
        text = script.read_text()
        ssh = self.root / 'ssh'
        patches = [('SSH=/usr/bin/ssh ', 'SSH=%s ' % ssh)]
        if sys.platform != 'darwin':  # pc is for the Mac's own tools
            patches += [('date -u -v-60S', "date -u -d '-60 seconds'"), ('stat -f %z', 'stat -c %s'), ('base64 -D', 'base64 -d')]
        for old, new in patches:
            self.assertIn(old, text)
            text = text.replace(old, new)
        script.write_text(text)
        ssh.write_text(SSH % (sys.executable, str(self.root / 'tools/mac/remote')))
        ssh.chmod(0o755)
        # What the PC answers to each script, call by call; the last answer stands for the rest.
        self.plan = {
            'harness-pre': [[kv(ir_replay='0', ir_dvr='0', ffmpeg_asset='test'), 0]],
            'run': [[kv(encoder_use={'kairo_encoder_usage': 1, 'video': [IDLE]}, started='2026-12-27T20:15:00.000Z',
                        job_exit='0', job_reason='exited'), 0]],
            'harness-events': [[[], 0]],
        }

    def pc(self, *args):
        """Runs pc: its exit code, what it printed, and its calls to the PC."""
        (self.root / 'plan.json').write_text(json.dumps(self.plan))
        (self.root / 'calls.json').write_text('[]')
        done = subprocess.run([self.root / 'tools/mac/pc', *args], stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                              env={**os.environ, 'KAIRO_PC_KEY': str(self.root / 'no-key'), 'TMPDIR': str(self.root)})
        return done.returncode, done.stdout, json.loads((self.root / 'calls.json').read_text())

    def kept(self):
        """The folder of the only run so far."""
        [folder] = (self.root / '.dogfood/harness').iterdir()
        return folder


class Pc(StandIn):
    GAME = ['--game', 'MyGame.exe', '--owner-present']

    def setUp(self):
        super().setUp()
        self.comparison = Comparison()
        self.plan.update({
            'harness-fetch': [[kv(result_exit='0', result_reason='exited', harness_json=self.comparison.report), 0]],
            'harness-compare': [[kv(stats=self.comparison.document()), 0]],
        })

    def pc(self, *args):
        """pc harness compare."""
        return super().pc('harness', 'compare', *args)

    def test_what_it_refuses_never_reaches_the_pc(self):
        for args, why in (
                ([], '--game is required'),
                (['--game', 'MyGame.exe'], "Every other job stops for a game, a fullscreen window or their input; this one doesn't"),
                (['--owner-present', '--game', 'VALORANT-Win64-Shipping.exe'], 'use a single-player game'),
                (['--owner-present', '--game', 'league of legends.EXE'], 'use a single-player game'),
                (['--owner-present', '--game', 'cs2.exe'], 'use a single-player game'),
                (['--owner-present', '--game', 'C:\\Games\\MyGame.exe'], 'without a folder'),
                (['--owner-present', '--game', 'Games/MyGame.exe'], 'without a folder'),
                (['--owner-present', '--game', "It's.exe"], 'without a folder'),
                (['--owner-present', '--game', 'MyGame'], "Details tab"),
                (['--owner-present', '--game', '.exe'], "Details tab"),
                ([*self.GAME, '--force'], '--force goes with --judge'),
                ([*self.GAME, '--target', 'desktop'], '--target takes'),
                ([*self.GAME, '--encoder', 'libx264'], '--encoder takes'),
                ([*self.GAME, '--picture', 'test'], '--picture test goes with'),
                ([*self.GAME, '--seconds', '61'], '--seconds takes'),
                ([*self.GAME, '--seconds', '4'], '--seconds takes'),
                ([*self.GAME, '--seconds', '010'], '--seconds takes'),
                (['--judge', '20261227'], '--judge takes'),
                (['--judge', '20261227-201500'], 'this Mac started no compare-20261227-201500'),
                ([*self.GAME, '--judge', '20261227-201500'], '--judge starts nothing')):
            with self.subTest(args=args):
                code, said, calls = self.pc(*args)
                self.assertEqual((code, calls), (2, []), said)
                self.assertIn(why, said)
                self.assertFalse((self.root / '.dogfood').exists())

    def test_one_job_from_start_to_verdict(self):
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual(code, 0, said)
        self.assertEqual(said.splitlines()[-1], 'VERDICT: at most 5%: fine for a quick look')
        self.assertIn('hands off for about 8 minutes;', said)
        self.assertEqual([c[0] for c in calls], ['harness-pre', 'run', 'harness-events', 'harness-fetch', 'harness-compare'])
        stamp = self.kept().name
        run = calls[1][1]
        # The owner said that it may run, over their fullscreen game.
        self.assertEqual((run['Force'], run['FullscreenRefuses'], run['Wait']), ('$true', '$false', '1230'))
        job = json.loads(base64.b64decode(run['JobB64'].strip("'")))
        self.assertEqual(job, {
            'id': 'compare-' + stamp,
            'cmd': ['C:\\kairo\\bin\\current\\kairo-harness.exe', 'compare', '--run-id', 'compare-' + stamp,
                    '--game', 'MyGame.exe', '--target', 'window', '--encoder', 'h264_amf', '--picture', 'game',
                    '--seconds', '60'],
            'cwd': 'C:\\kairo\\logs', 'max_seconds': 1200, 'abort_on_input': False, 'window': 'hidden',
            'keep_screens_on': True, 'cover_displays': [], 'game_stops_off_owner_present': True})
        asked = calls[4][1]
        # Run 2's first try was void.
        self.assertEqual(asked['Runs'], "@('run1a-1','run2b-2','run3b-1','run4a-1','run5a-1','run6b-1')")
        self.assertEqual((asked['A'], asked['B']), ("@('run1a-1','run4a-1','run5a-1')", "@('run2b-2','run3b-1','run6b-1')"))
        self.assertEqual(asked['Game'], "'MyGame-Win64-Shipping.exe'")  # the report's
        for name in ('pm-stats', 'ab-stats'):
            sent = base64.b64decode(asked[name].strip("'"))
            self.assertEqual(sent, (ROOT / 'tools/pc/bench' / (name + '.ps1')).read_bytes())
        kept = {p.name for p in self.kept().iterdir()}
        self.assertEqual(kept, {'pre.json', 'encoder-use.json', 'harness.json', 'stats.json', 'compare.txt'})
        self.assertIn('programs using a video engine just before: none', said)

    def test_the_verdict_is_the_exit_code(self):
        slow = Comparison({2: 180.0, 3: 181.0, 6: 179.0})
        self.plan['harness-compare'] = [[kv(stats=slow.document()), 0]]
        self.assertEqual(self.pc(*self.GAME)[0], 1)

    def test_numbers_that_can_not_be_read_are_no_verdict(self):
        self.plan['harness-compare'] = [[['error: the statistics scripts did not load'], 1]]
        code, said, _ = self.pc(*self.GAME)
        self.assertEqual(code, 3, said)
        self.assertIn("VERDICT: can't be judged", said.splitlines()[-1])

    def test_a_short_try_keeps_the_owners_hands_off_for_less(self):
        # The stand-in's report is a full run's whatever was asked for, so the verdict says nothing here.
        _, said, _ = self.pc(*self.GAME, '--seconds', '5')
        self.assertIn('hands off for about 2 minutes;', said)

    def test_a_job_that_never_started_is_no_verdict(self):
        self.plan['run'] = [[['error: the task is missing'], 1]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual((code, [c[0] for c in calls]), (3, ['harness-pre', 'run']), said)
        self.assertFalse((self.kept() / 'tdr-pending').exists())

    def test_a_job_that_failed_leaves_its_logs_and_no_verdict(self):
        report = copy.deepcopy(self.comparison.report)
        report.update(exit_code=1, reason='FFmpeg delivered no pictures: its log says why', runs=report['runs'][:1])
        self.plan['run'][0][1] = 1
        self.plan['harness-fetch'] = [[kv(harness_json=report), 0],
                                      [kv(**{'harness_json': report, 'run2b-1_ffmpeg_log': {'a': 'log'}}), 0]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual(code, 3, said)
        self.assertEqual([c[0] for c in calls][-3:], ['harness-fetch', 'harness-compare', 'harness-fetch'])
        # One run alone has no pair.
        self.assertEqual((calls[-2][1]['Runs'], 'A' in calls[-2][1]), ("@('run1a-1')", False))
        self.assertEqual(calls[-1][1]['Logs'], '$true')
        self.assertTrue((self.kept() / 'run2b-1.ffmpeg.log').is_file())
        self.assertIn("the job didn't finish: FFmpeg delivered no pictures", said.splitlines()[-1])

    def test_a_job_that_was_stopped_leaves_no_trace_session(self):
        self.plan['run'][0][1] = 6
        self.plan['harness-fetch'] = [[[], 0]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual(code, 6, said)
        # The clean-up, without a run to read.
        self.assertEqual(calls[-1][0], 'harness-compare')
        self.assertNotIn('Runs', calls[-1][1])

    def test_a_job_stopped_from_outside_leaves_no_trace_session(self):
        # Its task was ended, kairo-devrun with it: there is no result, and so no report to fetch.
        started = [line for line in self.plan['run'][0][0] if 'job_' not in line]
        self.plan['run'] = [[started, 1]]
        self.plan['harness-fetch'] = [[['error: the job has no result'], 1], [['error: the job has no result'], 1],
                                      [kv(**{'run2b-1_ffmpeg_log': {'a': 'log'}}), 0]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual(code, 3, said)
        self.assertEqual([c[0] for c in calls][-2:], ['harness-compare', 'harness-fetch'], said)
        self.assertNotIn('Runs', calls[-2][1])
        self.assertEqual(calls[-1][1]['Logs'], '$true')
        self.assertTrue((self.kept() / 'run2b-1.ffmpeg.log').is_file())
        self.assertEqual(said.splitlines()[-1], "VERDICT: can't be judged: the job left no report")
        # And --judge does the same later.
        self.plan['harness-fetch'] = [[['error: the job has no result'], 1], [[], 0]]
        code, said, calls = self.pc('--judge', self.kept().name, '--force')
        self.assertEqual((code, [c[0] for c in calls]), (3, ['harness-fetch', 'harness-compare', 'harness-fetch']), said)

    def test_a_reset_of_the_display_driver_stops_everything(self):
        self.plan['harness-events'] = [[[], 7]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual((code, calls[-1][0]), (7, 'harness-events'), said)
        # And blocks the next one.
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual((code, calls), (7, []), said)
        self.assertIn('during compare-', said)

    def test_a_reset_check_that_failed_leaves_the_numbers_in_doubt(self):
        self.plan['harness-events'] = [[[], 1]]
        code, said, _ = self.pc(*self.GAME)
        self.assertEqual(code, 3, said)

    def test_a_dropped_connection_is_judged_later(self):
        self.plan['run'] = [[[], 255]]
        code, said, calls = self.pc(*self.GAME)
        stamp = self.kept().name
        self.assertEqual((code, calls[-1][0]), (255, 'run'), said)
        self.assertIn('pc harness compare --judge ' + stamp, said)
        # While the job still runs, there is nothing to judge.
        self.plan['harness-events'] = [[[], 5]]
        self.assertEqual(self.pc('--judge', stamp)[0], 5)
        self.plan['harness-events'] = [[[], 0]]
        code, said, calls = self.pc('--judge', stamp)
        self.assertEqual((code, [c[0] for c in calls]), (0, ['harness-events', 'harness-fetch', 'harness-compare']), said)
        self.assertEqual(calls[0][1]['Id'], "'compare-%s'" % stamp)
        self.assertEqual(calls[1][1]['Force'], '$false')
        # Again: the report is here, the numbers come anew.
        code, said, calls = self.pc('--judge', stamp, '--force')
        self.assertEqual((code, [c[0] for c in calls], calls[0][1]['Force']), (0, ['harness-compare'], '$true'), said)

    def test_a_job_without_a_report_is_no_verdict(self):
        self.plan['harness-fetch'] = [[kv(result_exit='3221225781', result_reason='exited'), 0]]
        code, said, calls = self.pc(*self.GAME)
        self.assertEqual(code, 3, said)
        self.assertIn('job exit 3221225781, exited', said)
        self.assertIn('harness-compare', [c[0] for c in calls])
        self.assertEqual(said.splitlines()[-1], "VERDICT: can't be judged: the job left no report")


if __name__ == '__main__':
    unittest.main()
