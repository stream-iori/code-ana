"""Git helpers for isolated worktrees."""
import subprocess


def git(root, *args):
    return subprocess.check_output(
        ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test',
         '-c', 'commit.gpgsign=false', *args], cwd=root, text=True,
        stderr=subprocess.STDOUT,
    ).strip()


def commit(root, message):
    git(root, 'add', '--all', '--force')
    git(root, 'commit', '-m', message)
    return git(root, 'rev-parse', 'HEAD')
