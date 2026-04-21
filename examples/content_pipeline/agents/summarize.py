"""Agent: summarize an article via LiteLLM routing to an openai backend."""

import litellm


def summarize(text: str) -> str:
    response = litellm.completion(
        model="openai/gpt-4o-mini",
        temperature=0.0,
        messages=[
            {"role": "system",
             "content": "Summarize the article in exactly two sentences. "
                        "Plain prose, no bullets, no quotes."},
            {"role": "user", "content": text},
        ],
    )
    return response.choices[0].message.content.strip()


if __name__ == "__main__":
    import sys
    print(summarize(sys.argv[1]))
