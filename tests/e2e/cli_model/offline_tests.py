"""Offline runner checks for the local gate. No SDK, model or tokenizer required."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import __main__ as runner
from . import codex, commands, information, replay, space, tokens


class ModelTests(unittest.TestCase):
    def test_codex_answer_preserves_source_and_requires_one_object(self):
        reply = '{"text":"static int start() { return answer(41); }","method":"answer"}'
        self.assertEqual(codex.parse_answer(reply),
                         dict(text='static int start() { return answer(41); }', method='answer'))
        for invalid in ('', 'not JSON', '[]', reply + reply, 'answer ' + reply):
            with self.subTest(invalid=invalid):
                self.assertIsNone(codex.parse_answer(invalid))

    def test_codex_verification_model_allowlist(self):
        self.assertEqual(codex.SAMPLES, ('gpt-6.1-terra', 'gpt-6.1-terra', 'gpt-6-luna'))
        for model in codex.SAMPLES:
            for home in [None, '/tmp/fixture']:
                argv = codex.command(model, home=home)
                self.assertEqual(argv[argv.index('--model')+1], model)
                self.assertIn('model_reasoning_effort="medium"', argv)
                self.assertIn('--ignore-user-config', argv)
        with self.assertRaises(ValueError):
            codex.command('other-model')


class RunnerTests(unittest.TestCase):
    def test_default_mode_measures_each_suite_without_starting_codex(self):
        for name, suite in runner.SUITES.items():
            with self.subTest(suite=name), patch.object(suite, 'measure') as measure, \
                    patch.object(codex, 'preflight') as preflight:
                runner.main([name, '--evidence', 'new dir', '--baseline', 'base'])
                args = measure.call_args.args[0]
                self.assertFalse(args.codex)
                self.assertEqual(args.evidence, Path('new dir'))
                preflight.assert_not_called()

    def test_live_queries_require_both_builds(self):
        with patch.object(commands, 'measure') as measure, redirect_stderr(StringIO()):
            with self.assertRaises(SystemExit):
                runner.main(['commands', '--evidence', 'new', '--codex'])
            measure.assert_not_called()
            runner.main(['commands', '--evidence', 'new', '--baseline', 'base', '--codex'])
            self.assertTrue(measure.call_args.args[0].codex)
        self.assertIn('codeana-export-java-inputs', commands.COMMAND_BINARIES)

    def test_replay_requires_existing_transcripts_on_both_sides(self):
        with TemporaryDirectory() as folder, patch.object(codex, 'preflight') as preflight:
            root = Path(folder)
            (root/'base').mkdir()
            for case in tokens.QUESTIONS:
                (root/'base'/f'{case}.transcript').write_text('baseline')
            with self.assertRaisesRegex(FileNotFoundError, 'head/'):
                runner.main(['tokens', '--evidence', folder, '--codex'])
            preflight.assert_not_called()

    def test_transcript_suites_keep_their_own_questions_and_thresholds(self):
        for name, suite in [('tokens', tokens), ('information', information), ('space', space)]:
            with self.subTest(suite=name), patch.object(replay, 'sessions') as sessions:
                runner.main([name, '--evidence', 'existing', '--codex'])
                sessions.assert_called_once_with(Path('existing').resolve(), suite.QUESTIONS,
                                                 require_each=name != 'information')

    def test_replay_scores_each_model_separately_and_preserves_receipts(self):
        def respond(model, prompt, root, path):
            side = 'head' if 'head transcript' in prompt else 'base'
            usage = dict(input_tokens=10 if side == 'base' else 9)
            item = dict(type='agent_message', text='{"count":2}')
            events = [dict(type='item.completed', item=item), dict(type='turn.completed', usage=usage)]
            return CompletedProcess([], 0, '\n'.join(map(json.dumps, events)), '')

        questions = {'count': ('How many?', dict(count=2))}
        with TemporaryDirectory() as folder, patch.object(codex, 'preflight'), \
                patch.object(codex, 'run', side_effect=respond) as run, redirect_stdout(StringIO()):
            root = Path(folder)
            for side in ('base', 'head'):
                (root/side).mkdir()
                (root/side/'count.transcript').write_text(f'{side} transcript')
            replay.sessions(root, questions, require_each=True)
            self.assertEqual([c.args[0] for c in run.call_args_list],
                             [model for model in codex.SAMPLES for _ in range(2)])
            self.assertEqual(json.loads((root/'codex-summary.json').read_text()),
                             {model: {'count': {'base': 10, 'head': 9}} for model in codex.MODELS})
            with self.assertRaises(FileExistsError):
                replay.sessions(root, questions, require_each=True)
