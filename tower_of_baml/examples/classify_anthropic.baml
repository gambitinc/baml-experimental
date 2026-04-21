client<llm> A {
  provider anthropic
  options {
    model "claude-3-5-haiku-20241022"
    max_tokens 10
    api_key env.ANTHROPIC_API_KEY
  }
}
function Classify(text: string) -> string {
  client A
  prompt #"
    {{ _.role("system") }}
    Classify the sentiment of the text. Reply with exactly one word: positive, negative, or neutral.
    {{ _.role("user") }}
    {{ text }}
  "#
}
