import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import sprint_start


class SprintStartTest(unittest.TestCase):
    def test_reader_paint_does_not_mask_missing_platform_frame(self):
        trace = [
            json.dumps({"launch": "a", "phase": "process_start", "elapsed_ms": 0}),
            json.dumps({"launch": "a", "phase": "reader_first_paint", "elapsed_ms": 100}),
        ]
        result = sprint_start.parse_diagnostic_tail(trace, fallback_to_reader=False)
        self.assertEqual(result["reader_first_paint_ms"], 100)
        self.assertIsNone(result["first_frame_ms"])

    def test_gate_reports_slow_wall_time_and_missing_launches(self):
        for measurements, expected in [
            ([(100, 200, 251), (110, 210, 260)], "200.00/210.00 ms · START OK"),
            ([(100, 200, 301), (110, 210, 260)], "200.00/210.00 ms · START SLOW"),
            ([(100, 300.02, 320), None], "300.02/NA ms · START SLOW"),
            ([(100, 299, 300), None], "299.00/NA ms · START BLOCKED"),
        ]:
            with self.subTest(measurements=measurements), \
                    patch.object(sprint_start, "measure", side_effect=measurements) as measure, \
                    patch("builtins.print") as output:
                sprint_start.run(Path("Okilum.app"), "123", 300)
                self.assertIn(expected, output.call_args.args[0])
                self.assertNotEqual(measure.call_args_list[0].args[1], measure.call_args_list[1].args[1])

    def test_idle_unknown_or_below_threshold_refuses_to_spawn(self):
        with tempfile.TemporaryDirectory() as directory, \
                patch.object(sprint_start, "idle", return_value=False), \
                patch.object(sprint_start, "isolated_process") as launch:
            self.assertIsNone(sprint_start.measure(Path("okilum"), Path(directory) / "first", "123"))
            launch.assert_not_called()

    def test_appkit_prewarm_is_opt_in_and_requires_acknowledgement(self):
        with patch.dict(sprint_start.os.environ, {"OKILUM_SPRINT_PREWARM_APPKIT": "1"}), \
                patch.object(sprint_start.subprocess, "run") as run, patch("builtins.print") as output:
            run.return_value.stdout = "build: 123\n"
            sprint_start.warm(Path("okilum"), "123")
            self.assertNotIn("OKILUM_SPRINT_PREWARM_APPKIT", run.call_args.kwargs["env"])
            self.assertIn("headless prewarm: OK", output.call_args.args[0])

            sprint_start.warm(Path("okilum"), "123", appkit=True)
            self.assertEqual(run.call_args.kwargs["env"]["OKILUM_SPRINT_PREWARM_APPKIT"], "1")
            self.assertIn("AppKit prewarm: unsupported", output.call_args.args[0])

            run.return_value.stdout = "appkit-prewarm: ok\n"
            sprint_start.warm(Path("okilum"), "123", appkit=True)
            self.assertIn("AppKit prewarm: OK", output.call_args.args[0])
