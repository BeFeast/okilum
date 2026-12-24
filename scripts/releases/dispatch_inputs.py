"""Whether a run's recorded dispatch inputs are the ones its workflow file declares."""
from pathlib import Path
import re

WORKFLOWS = Path(__file__).resolve().parents[2] / '.forgejo/workflows'


def declared(workflow):
    """Input name -> whether a record may lack it, read from the workflow (no YAML module on operator hosts).

    Forgejo leaves out an optional input whose value is the empty string; every
    other input, a false boolean included, is always recorded.
    """
    text = (WORKFLOWS / workflow).read_text()
    block = re.search(r'^  workflow_dispatch:\n    inputs:\n((?: {6}.*\n|\s*\n)+)', text, re.M)[1]
    inputs = re.findall(r'^ {6}([\w-]+):\n((?: {8}.*\n)*)', block, re.M)
    return {name: "        default: ''\n" in body and 'required: true' not in body for name, body in inputs}


def as_declared(workflow, inputs):
    """False for an unknown key, or a missing one that Forgejo would have recorded."""
    known = declared(workflow)
    return set(inputs) <= set(known) and all(name in inputs or optional for name, optional in known.items())
