"""Check the hosted Sync tutorial independently of the bundled offline player."""
from html.parser import HTMLParser
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]


class TutorialPage(HTMLParser):
    def __init__(self, html):
        super().__init__()
        self.sections = {}
        self.section = None
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        if tag == "section":
            self.section = dict(attrs).get("id")
            if self.section is not None:
                self.sections[self.section] = []

    def handle_endtag(self, tag):
        if tag == "section":
            self.section = None

    def handle_data(self, data):
        if self.section is not None:
            self.sections[self.section].append(data)


class HostedSyncTutorial(unittest.TestCase):
    def test_windows_section_covers_signed_setup_and_pairing_in_order(self):
        html = (ROOT / "web/sync-tutorial/index.html").read_text(encoding="utf-8")
        page = TutorialPage(html)
        self.assertIn("windows", page.sections, "Hosted tutorial is missing the On Windows section")
        windows = " ".join("".join(page.sections["windows"]).split())
        expected = (
            "On Windows", "Setup.exe", "portable ZIP", "Windows Firewall", "Syncthing and Okilum",
            "Share with another computer…", "Create pairing link", "Copy link",
            "Get notes from another computer", "Request connection",
            "return to Okilum", "Device ID", "Approve",
            "Choose folder", "Start first sync", "edit on each computer",
        )
        position = 0
        for phrase in expected:
            match = windows.find(phrase, position)
            self.assertNotEqual(match, -1, f"Missing or out of order: {phrase}")
            position = match + len(phrase)
        self.assertNotIn(
            "toast",
            windows.lower(),
            "Windows pairing approval happens in Okilum, not via Windows toast action buttons",
        )
