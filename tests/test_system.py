"""System helpers that every page and every worker rely on: file lock, persistent memo, load monitor, installer."""
import os
import subprocess
import threading
import time

import numpy as np
import pytest

from omni.core import monitor, update
from omni.core.filelock import file_lock
from omni.core.memo import DiskMemo


def test_lock_lets_one_worker_in_at_a_time(tmp_path):
    lock, inside, most = tmp_path / "sub" / "registry.lock", [], []

    def work():
        with file_lock(lock):
            inside.append(1)
            most.append(len(inside))
            time.sleep(0.01)
            inside.pop()
    threads = [threading.Thread(target=work) for _ in range(6)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert most == [1] * 6 and not lock.exists()


def test_lock_of_a_dead_process_is_taken_over(tmp_path):
    lock = tmp_path / "registry.lock"
    lock.touch()
    os.utime(lock, (time.time() - 600,) * 2)
    start = time.monotonic()
    with file_lock(lock, timeout=5):
        assert lock.exists()
    assert time.monotonic() - start < 1 and not lock.exists()


def test_lock_held_too_long_does_not_block_a_build(tmp_path):
    lock = tmp_path / "registry.lock"
    lock.touch()
    ran = False
    with file_lock(lock, timeout=0.05):
        ran = True
    assert ran and lock.exists()        # the lock of the other process is left to it


def test_lock_is_released_after_an_error(tmp_path):
    lock = tmp_path / "registry.lock"
    with pytest.raises(ValueError), file_lock(lock):
        raise ValueError
    assert not lock.exists()


def test_memo_is_kept_between_sessions(tmp_path):
    key = DiskMemo("hulls", directory=tmp_path).key(np.arange(4), b"x", {"b": 1, "a": 2}, 0.5)
    DiskMemo("hulls", directory=tmp_path).put(key, [1, 2])
    again = DiskMemo("hulls", directory=tmp_path)
    assert again.get(key) == [1, 2] and again.get("unknown") is None


def test_memo_key_depends_on_everything_the_value_does(tmp_path):
    memo = DiskMemo("hulls", directory=tmp_path)
    a = np.arange(4, dtype=np.int32)
    keys = {memo.key(a), memo.key(a.astype(np.int64)), memo.key(a.reshape(2, 2)), memo.key(a, 1), memo.key(a, 2),
            DiskMemo("hulls", "2", tmp_path).key(a), DiskMemo("other", directory=tmp_path).key(a)}
    assert len(keys) == 7
    assert memo.key({"a": 1, "b": 2}) == memo.key({"b": 2, "a": 1})


def test_damaged_memo_never_breaks_a_conversion(tmp_path):
    (tmp_path / "memo_hulls.sqlite").write_bytes(b"not a database" * 100)
    memo = DiskMemo("hulls", directory=tmp_path)
    memo.put("k", 1)
    assert DiskMemo("hulls", directory=tmp_path).get("k") is None


@pytest.mark.parametrize("out, load", [("RTX, 42, 60, 1000, 8000, 120.5\n", 42.0), ("RTX, [N/A], 60, 1000, 8000, [N/A]\n", None)])
def test_gpu_reading(monkeypatch, out, load):
    monkeypatch.setattr(monitor, "_gpu_cache", (0.0, None))
    monkeypatch.setattr(monitor.shutil, "which", lambda _: "nvidia-smi")
    monkeypatch.setattr(monitor.subprocess, "run", lambda *a, **k: subprocess.CompletedProcess(a, 0, out, ""))
    value = monitor.gpu()
    assert value and value["name"] == "RTX" and value["load"] == load and value["mem_total"] == 8000.0


@pytest.mark.parametrize("out", ["", "driver error\n"])
def test_unreadable_gpu_is_absent(monkeypatch, out):
    monkeypatch.setattr(monitor, "_gpu_cache", (0.0, None))
    monkeypatch.setattr(monitor.shutil, "which", lambda _: "nvidia-smi")
    monkeypatch.setattr(monitor.subprocess, "run", lambda *a, **k: subprocess.CompletedProcess(a, 9, out, ""))
    assert monitor.gpu() is None


def test_installer_runs_silently_and_restarts_omni(monkeypatch, tmp_path):
    seen = []
    monkeypatch.setattr(update.subprocess, "Popen", lambda cmd, **kw: seen.append(cmd))
    update.install(tmp_path / "Omni-Setup-9.9.9.exe")
    assert seen == [[str(tmp_path / "Omni-Setup-9.9.9.exe"), "/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"]]
