from __future__ import annotations

import pytest


@pytest.fixture()
def okdo_home(tmp_path, monkeypatch):
    """把状态目录指到临时目录，避免测试污染 ~/.okdokit。"""
    home = tmp_path / "okdokit-home"
    home.mkdir()
    monkeypatch.setenv("OKDO_HOME", str(home))
    return home


@pytest.fixture()
def scripts_dir(tmp_path, monkeypatch):
    """门控脚本目录。"""
    d = tmp_path / "scripts"
    d.mkdir()
    monkeypatch.setenv("OKDO_GATE_DIRS", str(d))
    return d