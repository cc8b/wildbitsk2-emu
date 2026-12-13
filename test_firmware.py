"""Exercise the firmware cache offline using small, synthetic inputs."""
import gzip
import hashlib
from io import BytesIO
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import firmware


class FirmwareCache(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.cache = Path(temp.name)
        self.path = self.cache / "test.bin"
        self.data = b"test"
        files = {"roms/test.bin": (len(self.data), hashlib.sha256(self.data).hexdigest())}
        fixture = patch.object(firmware, "FILES", files)
        fixture.start()
        self.addCleanup(fixture.stop)

    @patch.object(firmware, "urlopen")
    def test_verify_once_then_use_the_cache(self, fetch):
        response = BytesIO(gzip.compress(self.data))
        response.headers = {"Content-Encoding": "gzip"}
        fetch.return_value = response
        firmware.install(self.cache)
        self.assertEqual(self.path.read_bytes(), self.data)
        firmware.install(self.cache)
        fetch.assert_called_once()

    @patch.object(firmware, "urlopen")
    def test_reject_truncation_wrong_digest_and_extra_bytes(self, fetch):
        for data in (self.data[:-1], b"fake", self.data + b"!"):
            response = BytesIO(data)
            response.headers = {}
            fetch.return_value = response
            with self.subTest(data=data), self.assertRaises(SystemExit):
                firmware.install(self.cache)
            self.assertFalse(self.path.exists())

    @patch.object(firmware, "urlopen")
    def test_leave_custom_firmware_untouched(self, fetch):
        self.path.write_bytes(b"mine")
        with self.assertRaises(SystemExit):
            firmware.install(self.cache)
        fetch.assert_not_called()
        self.assertEqual(self.path.read_bytes(), b"mine")


if __name__ == "__main__":
    unittest.main()
