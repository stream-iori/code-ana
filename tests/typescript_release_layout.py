"""Keep the installed paths of the JS/TS release fixtures stable across runs."""

from contextlib import contextmanager
import fcntl
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile

from acceptance_support import sha256


ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def release_layout(root):
    target = ROOT/'target'
    target.mkdir(exist_ok=True)
    with (target/'.typescript-release-layout.lock').open('a') as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise ValueError('another JS/TS release test is using the runtime paths') from error
        commands = subprocess.check_output(['/bin/ps', '-axo', 'comm='], text=True)
        if any(command.strip().startswith(str(root.resolve()) + '/')
               for command in commands.splitlines()):
            raise ValueError(f'JS/TS release runtime is still active: {root}')
        yield


def stage_files(source, destination, names=None):
    if names is None:
        names = [path.relative_to(source) for path in source.rglob('*') if path.is_file()]
    expected = set(map(Path, names))
    if destination.is_symlink():
        raise ValueError(f'JS/TS release staging path is a symlink: {destination}')
    destination.mkdir(parents=True, exist_ok=True)
    for path in destination.rglob('*'):
        if path.is_symlink() or (path.is_file() and path.relative_to(destination) not in expected):
            raise ValueError(f'unexpected file in JS/TS release layout: {path}')
    for name in sorted(expected):
        original, installed = source/name, destination/name
        if installed.is_file() and sha256(installed) == sha256(original):
            if stat.S_IMODE(installed.stat().st_mode) != stat.S_IMODE(original.stat().st_mode):
                shutil.copymode(original, installed)
            continue
        installed.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=installed.parent, delete=False) as temporary:
            staged = Path(temporary.name)
        try:
            shutil.copy2(original, staged)
            os.replace(staged, installed)
        finally:
            staged.unlink(missing_ok=True)


def stage_sdk_link(destination, source):
    destination.parent.mkdir(parents=True, exist_ok=True)
    if destination.is_symlink() and destination.resolve() == source.resolve():
        return
    if destination.exists() and not destination.is_symlink():
        raise ValueError(f'JS/TS release SDK staging path is occupied: {destination}')
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        staged = Path(temporary)/'sdk'
        staged.symlink_to(source, target_is_directory=True)
        os.replace(staged, destination)
