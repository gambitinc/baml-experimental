"""Orchestrator: composes the agents into a full pipeline.

Skipped because tower doesn't handle classes or multi-function
composition. You'd invoke these from the caller language.
"""

from dataclasses import dataclass


@dataclass
class ArticleBrief:
    headline: str
    topic: str
    entities: str
    summary: str
    url: str


class PipelineOrchestrator:
    def __init__(self, share_host: str, share_token: str) -> None:
        self.share_host = share_host
        self.share_token = share_token

    def process(self, text: str, slug: str) -> ArticleBrief:
        from ..ingest.fetch_headline import fetch_headline
        from ..agents.classify_topic import classify_topic
        from ..agents.extract_entities import extract_entities
        from ..agents.summarize import summarize
        from ..utils.build_share_url import build_share_url
        return ArticleBrief(
            headline=fetch_headline(text),
            topic=classify_topic(text),
            entities=extract_entities(text),
            summary=summarize(text),
            url=build_share_url(self.share_host, slug, self.share_token),
        )
