client<llm> MyClient {
  provider openai
  options {
    model "gpt-4o-mini"
    temperature 0.0
    api_key env.OPENAI_API_KEY
  }
}

function Classify(text: string) -> string {
  client MyClient
  prompt #"
    {{ _.role("system") }}
    Classify the sentiment of the text. Reply with exactly one word: positive, negative, or neutral.
    {{ _.role("user") }}
    {{ text }}
  "#
}