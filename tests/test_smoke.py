import okdokit


def test_version_is_semver():
    parts = okdokit.__version__.split(".")
    assert len(parts) == 3
    assert all(p.isdigit() for p in parts)