"""Coordinate use of the fixed development binaries and installed SDKs."""
from contextlib import contextmanager
import fcntl
import subprocess

from coverage_support import ROOT
from gate_shards import GateFailure, read_json, require


TARGET = ROOT/'target'
STAGE_JOURNAL = TARGET/'.local-gate-staged.json'


@contextmanager
def stable_path_lock():
    TARGET.mkdir(exist_ok=True)
    with (TARGET/'.local-test-gate.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise GateFailure('another local gate holds the development binary paths') from error
        yield


def require_inactive_runtime():
    prefixes = tuple(str(TARGET/profile) + '/codeana-' for profile in ('debug', 'release'))
    listing = subprocess.check_output(['ps', '-axo', 'pid=,comm='], text=True)
    active = [pid for pid, command in (line.strip().split(None, 1) for line in listing.splitlines())
              if command.startswith(prefixes)]
    require(not active, 'stop runtimes using the development binaries before the gate: ' + ','.join(active))


def sdk_files(directory):
    manifest = directory/'manifest.json'
    require(manifest.is_file(), f'missing SDK manifest {manifest}')
    files = [manifest]
    data = read_json(manifest)
    parent = directory.parent if data['backend']['kind'] == 'java' else directory
    for key in data['files']:
        file = parent/key
        require(file.is_file(), f'incomplete SDK: {file}')
        files.append(file)
    return files
