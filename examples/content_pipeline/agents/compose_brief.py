"""Agent: compose a research brief from two structured inputs.

Two string params (topic, text) interleaved inside a single user message.
Exercises http_static multi-param via f-string.
"""

import os
from openai import OpenAI

client = OpenAI(api_key=os.environ.get("OPENAI_API_KEY", ""))


def compose_brief(topic: str, text: str) -> str:
    response = client.chat.completions.create(
        model="gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Compose a one-paragraph research brief. "
                        "Use neutral, declarative sentences."},
            {"role": "user",
             "content": f"Topic: {topic}\nArticle text:\n{text}"},
        ],
    )
    return response.choices[0].message.content.strip()


if __name__ == "__main__":
    import sys
    print(compose_brief(sys.argv[1], sys.argv[2]))
