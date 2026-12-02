import pytest

from hf_dsstv.station.rigmode import is_sideband_mode


@pytest.mark.parametrize("mode", [
    "USB", "LSB", "usb",
    "USB-D", "LSB-D", "USB-D1", "LSB-D3", "USBD", "USB-DATA",  # Icom
    "DATA-U", "DATA-L", "DATA-USB", "DATA USB", "DATA_LSB",   # Yaesu, Kenwood
    "PKTUSB", "PKTLSB",                                       # Hamlib
    "DIGU", "DIGL",                                           # Flex
])
def test_sideband_modes_allowed(mode):
    assert is_sideband_mode(mode) is True


@pytest.mark.parametrize("mode", [
    "CW", "CW-R", "CWL", "AM", "FM", "NFM", "WFM", "RTTY", "RTTY-L",
    "DMR",              # PMR-171 "DIGI"
    "PKT", "PKTFM", "DATA", "DATA-R", "DATA-FM", "DIG", "mode 42",
])
def test_other_modes_refused(mode):
    assert is_sideband_mode(mode) is False


@pytest.mark.parametrize("mode", [None, "", "  "])
def test_no_readout(mode):
    assert is_sideband_mode(mode) is None
