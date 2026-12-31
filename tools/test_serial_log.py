import re
import unittest
from pathlib import Path

import serial_log

GBA_DISPLAY = Path(__file__).resolve().parents[1] / "teensy/src/gba_display.rs"


class LoadLine(unittest.TestCase):
    def line(self, *values):
        """ファームウェアの書式文字列に値を入れた、実際に届く行。"""
        template = re.search(r'log::info!\(\s*"(gba: [^"]*)"', GBA_DISPLAY.read_text())[1]
        return "[INFO gba_teensy]: " + template.format(*values) + "\r\n"

    def test_only_overload_is_shown(self):
        self.assertFalse(serial_log.is_worth_showing(self.line(59, 7, 40, 100, 0, 0)))
        self.assertTrue(serial_log.is_worth_showing(self.line(59, 7, 40, 101, 0, 0)))
        self.assertTrue(serial_log.is_worth_showing(self.line(58, 1, 40, 90, 2, 2)))

    def test_other_lines_are_shown(self):
        self.assertTrue(serial_log.is_worth_showing("[WARN gb_teensy]: SAI2 stalled: audio pacing disabled\r\n"))


if __name__ == "__main__":
    unittest.main()
