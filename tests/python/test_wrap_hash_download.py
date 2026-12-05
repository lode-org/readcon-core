"""A published asset that cannot be downloaded is a failed byte check."""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def test_a_failed_asset_download_is_not_success() -> None:
    fetch = (ROOT / "scripts" / "cxx-wrap-fetch.sh").read_text(encoding="utf-8")
    check = (ROOT / "scripts" / "check_cxx_wrap_pin.sh").read_text(encoding="utf-8")
    gate = (ROOT / "scripts" / "check_wrap_hash.sh").read_text(encoding="utf-8")
    sot = (ROOT / "scripts" / "check_version_sot.sh").read_text(encoding="utf-8")
    assert "could not be downloaded" in fetch
    assert '"$curl_status" -eq 0 && "$http_code" == "404"' in fetch
    assert "exit 1" in fetch
    assert "not published yet" not in check
    assert "not published yet" not in gate
    assert "will upload" not in gate
    assert "unrecorded" in gate
    assert "check_cxx_wrap_pin.sh" in gate
    assert "check_cxx_wrap_pin.sh" in sot
