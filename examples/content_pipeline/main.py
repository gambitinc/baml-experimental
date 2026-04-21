"""CLI runner: ties everything together and prints a brief to stdout.

Skipped — the top-level function does file I/O and orchestration;
none of that is what tower verifies.
"""

import json
import sys
from .config.settings import SHARE_HOST, DEFAULT_WPM
from .nontranspilable.pipeline_orchestrator import PipelineOrchestrator
from .utils.estimate_reading_time import estimate_reading_time


def run_cli(text_path: str, slug: str, token: str) -> None:
    with open(text_path, "r", encoding="utf-8") as f:
        text = f.read()
    word_count = len(text.split())
    orchestrator = PipelineOrchestrator(SHARE_HOST, token)
    brief = orchestrator.process(text, slug)
    print(json.dumps({
        **brief.__dict__,
        "reading_time_min": estimate_reading_time(word_count, DEFAULT_WPM),
    }, indent=2))


if __name__ == "__main__":
    run_cli(sys.argv[1], sys.argv[2], sys.argv[3])
