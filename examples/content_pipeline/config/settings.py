"""Configuration constants.

No top-level function, so city skips this file.
"""

SHARE_HOST = "news.example.com"
DEFAULT_WPM = 250
MAX_RETRIES = 3
MODEL_NAMES = {
    "classify": "gpt-4o-mini",
    "summarize": "gpt-4o-mini",
    "extract":  "claude-3-5-haiku-20241022",
}
