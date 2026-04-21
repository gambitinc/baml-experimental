"""http_static example: sentiment classifier via the Anthropic SDK."""

import os
from anthropic import Anthropic

client = Anthropic(api_key=os.environ.get("ANTHROPIC_API_KEY", ""))


def classify(text: str) -> str:
    response = client.messages.create(
        model="claude-3-5-haiku-20241022",
        max_tokens=10,
        system="Classify the sentiment of the text. "
               "Reply with exactly one word: "
               "positive, negative, or neutral.",
        messages=[
            {"role": "user", "content": text},
        ],
    )
    return response.content[0].text.strip().lower()


if __name__ == "__main__":
    import sys
    print(classify(sys.argv[1]))
