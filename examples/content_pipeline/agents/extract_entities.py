"""Agent: extract named entities via the Anthropic SDK."""

import os
from anthropic import Anthropic

client = Anthropic(api_key=os.environ.get("ANTHROPIC_API_KEY", ""))


def extract_entities(text: str) -> str:
    response = client.messages.create(
        model="claude-3-5-haiku-20241022",
        max_tokens=256,
        system="Extract named entities (people, organizations, locations) "
               "from the article. Return a JSON array of objects with "
               "`name` and `type` fields. Output JSON only.",
        messages=[
            {"role": "user", "content": text},
        ],
    )
    return response.content[0].text.strip()


if __name__ == "__main__":
    import sys
    print(extract_entities(sys.argv[1]))
