from pathlib import Path
import re
import unittest

WORKFLOWS = Path(__file__).resolve().parents[2] / '.github/workflows'
RETRY = 'retry-starved-jobs.yml'


def uses_mac_runner(text):
    """Whether a workflow, or a workflow it calls, asks for a Mac machine."""
    called = re.findall(r'uses: \./\.github/workflows/(\S+)', text)
    return bool(re.search(r'\bmacos-\d+', text)) or any(
        uses_mac_runner((WORKFLOWS / name).read_text()) for name in called)


class RetryWorkflow(unittest.TestCase):
    def test_watches_every_workflow_that_waits_for_a_mac_runner(self):
        # `workflow_run` matches by name. A renamed or new workflow would lose
        # the retry without any error, so the list is checked against the files.
        retry = (WORKFLOWS / RETRY).read_text()
        watched = re.findall(r'^      - (.+)$', retry.split('workflows:\n', 1)[1].split('    types:', 1)[0], re.M)
        started_directly = {}
        for path in WORKFLOWS.glob('*.yml'):
            text = path.read_text()
            if path.name != RETRY and not re.search(r'^  workflow_call:', text, re.M):
                started_directly[re.search(r'^name: (.+)$', text, re.M)[1]] = text
        self.assertLessEqual(set(watched), set(started_directly))
        self.assertEqual(sorted(watched),
                         sorted(name for name, text in started_directly.items() if uses_mac_runner(text)))


if __name__ == '__main__':
    unittest.main()
