import tempfile
import unittest
from pathlib import Path

import verify


class QuietDiskTests(unittest.TestCase):
    def run_wait(self, readings):
        readings, slept, result = iter(readings), [], {}
        verify.wait_for_quiet_disk(result, read=lambda: next(readings), sleep=slept.append, tries=3)
        return result['disk_pressure'], slept

    def test_starts_at_once_on_a_quiet_disk(self):
        self.assertEqual(self.run_wait([0.4]), ({'before': 0.4, 'waited_seconds': 0}, []))

    def test_waits_until_the_disk_is_quiet(self):
        self.assertEqual(self.run_wait([47.1, 12.0, 4.9]), ({'before': 4.9, 'waited_seconds': 10}, [5, 5]))

    def test_gives_up_and_records_the_pressure(self):
        self.assertEqual(self.run_wait([30.0] * 4), ({'before': 30.0, 'waited_seconds': 15}, [5, 5, 5]))

    def test_goes_on_where_the_pressure_is_unknown(self):
        self.assertEqual(self.run_wait([None]), ({'before': None, 'waited_seconds': 0}, []))

    def test_reads_the_full_line_of_the_kernel(self):
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / 'io'
            self.assertIsNone(verify.disk_pressure(source))
            source.write_text('some avg10=9.50 avg60=1.00 avg300=0.10 total=1\nfull avg10=6.25 avg60=0.50 avg300=0.10 total=1\n')
            self.assertEqual(verify.disk_pressure(source), 6.25)


if __name__ == '__main__':
    unittest.main()
