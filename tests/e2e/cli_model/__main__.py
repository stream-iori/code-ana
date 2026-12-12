"""Compare CLI builds on fixed tasks. Only --codex runs model sessions."""
import argparse
from pathlib import Path

from product_support import ROOT

from . import codex, commands, information, replay, space, tokens


SUITES = {
    'commands': commands,
    'tokens': tokens,
    'information': information,
    'space': space,
}


def main(argv=None):
    parser = argparse.ArgumentParser(prog='just test-cli-model-e2e', description=__doc__)
    suites = parser.add_subparsers(dest='suite', required=True)
    for name, suite in SUITES.items():
        sub = suites.add_parser(name, help=suite.__doc__, description=suite.__doc__)
        sub.add_argument('--evidence', type=Path, required=True,
                         help='New output directory for measurement, existing directory for replay')
        sub.add_argument('--baseline', type=Path, required=suite is commands,
                         help='Baseline binaries for measurement')
        sub.add_argument('--candidate', type=Path, help='Candidate binaries (default: target/debug)')
        sub.add_argument('--stage-baseline', action='store_true',
                         help='Temporarily run the baseline at target/debug, then restore it')
        count = 2 * len(suite.QUESTIONS) * len(codex.SAMPLES)
        action = ('Run live queries after both builds pass' if suite is commands
                  else 'Replay previously measured transcripts without tools')
        sub.add_argument('--codex', action='store_true',
                         help=f'{action} ({count} sessions, Terra and Luna, {codex.EFFORT})')

    args = parser.parse_args(argv)
    suite = SUITES[args.suite]
    if args.codex and suite is not commands:
        if args.baseline or args.candidate or args.stage_baseline:
            parser.error('Transcript replay takes only --codex and --evidence')
        return replay.sessions(args.evidence.resolve(), suite.QUESTIONS,
                               require_each=suite is not information)
    if args.baseline is None:
        parser.error('--baseline is required for measurement')
    args.candidate = args.candidate or ROOT/'target/debug'
    suite.measure(args)


if __name__ == '__main__':
    main()
