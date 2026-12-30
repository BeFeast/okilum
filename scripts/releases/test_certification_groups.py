"""Certifications of different Stable candidates run in parallel; one source never overlaps itself."""
from pathlib import Path
import re
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
FORMER = "fast-${{ github.event_name }}-${{ github.ref }}-${{ inputs.certification_source != '' && github.run_id || 'ordinary' }}"
FIRST, SECOND = 'a' * 40, 'b' * 40


def evaluate(expression, source='', event='workflow_dispatch'):
    """Forgejo's value of the group. It has no run id yet, so github.run_id is ''."""
    context = {'github.event_name': event, 'github.ref': 'refs/heads/main', 'github.run_id': '',
               'inputs.certification_source': source}

    def operand(text):
        text = text.strip()
        if ' != ' in text:
            left, right = text.split(' != ')
            return operand(left) != operand(right)
        if ' == ' in text:
            left, right = text.split(' == ')
            return operand(left) == operand(right)
        if text.startswith("'") and text.endswith("'"):
            return text[1:-1]
        return context[text]  # an unknown context must fail the test

    def term(match):
        value = ''
        for alternative in match[1].split('||'):
            value = True
            for part in alternative.split('&&'):
                value = operand(part)
                if not value:
                    break
            if value:
                break
        return str(value)
    return re.sub(r'\$\{\{(.*?)\}\}', term, expression)


def finish_times(expression, runs):
    """Minutes at which each (source, created, duration) run ends; FIFO inside a group."""
    free, ends = {}, []
    for source, created, duration in runs:
        group = evaluate(expression, source)
        free[group] = max(created, free.get(group, 0)) + duration
        ends.append(free[group])
    return ends


class CertificationGroups(unittest.TestCase):
    def setUp(self):
        workflow = yaml.load((ROOT / '.forgejo/workflows/fast.yml').read_text(), Loader=yaml.BaseLoader)
        self.group = workflow['concurrency']['group']
        self.cancel = workflow['concurrency']['cancel-in-progress']

    def test_different_sources_are_independent_and_one_source_is_serialized(self):
        self.assertNotEqual(evaluate(self.group, FIRST), evaluate(self.group, SECOND))
        self.assertEqual(evaluate(self.group, FIRST), evaluate(self.group, FIRST))
        # Control: keyed on the empty run id, both sources shared one group.
        self.assertEqual(evaluate(FORMER, FIRST), evaluate(FORMER, SECOND))

    def test_an_ordinary_manual_run_cannot_cancel_a_certification(self):
        # An ordinary dispatch cancels whatever runs in its own group.
        self.assertEqual(evaluate(self.cancel), 'True')
        self.assertEqual(evaluate(self.cancel, FIRST), 'False')
        self.assertNotEqual(evaluate(self.group), evaluate(self.group, FIRST))
        self.assertEqual(evaluate(FORMER), evaluate(FORMER, FIRST))

    def test_nightly_and_ordinary_groups_are_unchanged(self):
        for event in ('schedule', 'workflow_dispatch'):
            self.assertEqual(evaluate(self.group, event=event), evaluate(FORMER, event=event))

    def test_replay_of_two_candidates(self):
        # Runs 44094/44095 of 23.12 and 44367/44368 of 24.12: dispatched together,
        # (duration of each in minutes), from the Forgejo API.
        for durations, observed in (((27.5, 27.5), 55.0), ((23.8, 24.5), 48.3)):
            runs = [(FIRST, 0, durations[0]), (SECOND, 0, durations[1])]
            with self.subTest(durations=durations):
                self.assertAlmostEqual(max(finish_times(FORMER, runs)), observed, delta=0.1)
                self.assertEqual(max(finish_times(self.group, runs)), max(durations))


if __name__ == '__main__':
    unittest.main()
