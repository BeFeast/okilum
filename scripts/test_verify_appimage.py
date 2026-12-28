import tempfile
import unittest
from pathlib import Path

import verify


class PublishedAppImageTests(unittest.TestCase):
    def check(self, content):
        with tempfile.TemporaryDirectory() as folder:
            binary = Path(folder) / 'app'
            binary.write_bytes(content)
            return verify.is_appimage(binary)

    def test_a_type_2_appimage_is_recognised(self):
        self.assertTrue(self.check(b'\x7fELF\x02\x01\x01\x00AI\x02' + bytes(8)))

    def test_a_plain_program_is_not(self):
        self.assertFalse(self.check(b'\x7fELF\x02\x01\x01' + bytes(12)))
        self.assertFalse(self.check(b''))


if __name__ == '__main__':
    unittest.main()
