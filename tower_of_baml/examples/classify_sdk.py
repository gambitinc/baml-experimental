"""http_static example: sentiment classifier using the openai SDK.

The transpiler never runs this code. verify/http_static.rs derives the
outgoing request purely by walking the AST for the
`<client>.chat.completions.create(**kwargs)` call and serializing the
kwargs to canonical JSON.
"""

import os
from openai import OpenAI

client = OpenAI(api_key=os.environ.get("OPENAI_API_KEY", ""))


def classify(text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Classify the sentiment of the text. "
                        "Reply with exactly one word: "
                        "positive, negative, or neutral."},
            {"role": "user", "content": text},
        ],
    )
    return response.choices[0].message.content.strip().lower()


if __name__ == "__main__":
    import sys
    print(classify(sys.argv[1]))
