# OpenAI Responses SSE fixtures, 2026-11-18

Synthetic, deterministic fixtures modeled on the official
[Responses streaming reference](https://developers.openai.com/api/reference/resources/responses/streaming-events)
and [function calling guide](https://developers.openai.com/api/docs/guides/function-calling#streaming),
consulted 2026-11-18. They are not captured provider responses or evidence of a
live qualification. Identifiers, text, counters and timestamps are synthetic.

The adapter accepts only the implemented closed subset: lifecycle events,
message text or refusal with a single content part, function calls, empty
annotations/logprobs and the represented response-object fields. It rejects
other event types, fields, nested variants, content parts and incomplete reasons
explicitly. No hosted tools, transport, network, credentials or model calls are
exercised. A real adapter requires documented version pinning, representative
provider fixtures, and qualification before use.

The `anthropic-messages-2026-11-18-*` fixtures are synthetic and based on the
official [Messages streaming guide](https://platform.claude.com/docs/en/build-with-claude/streaming)
and [stop-reason reference](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons),
consulted 2026-11-18. They cover text and client-side `tool_use` only, basic
usage counters, `ping`, and documented terminal reasons. Hosted tools, thinking,
citations, pause/continuation, rich usage variants and error events are rejected.
They do not demonstrate live interoperability or HTTP behavior.

The `*-2026-11-30-*` fixtures extend the corpus without changing any earlier
file. They remain synthetic and are not a captured provider answer.

- `openai-responses-2026-11-30-model-ignored.sse` and
  `anthropic-messages-2026-11-30-model-ignored.sse` answer the requested
  `fixture-model` under another reported model, `other-model`: a provider that
  accepts the `model` field but serves something else.
- `openai-responses-2026-11-30-arguments-split.sse` and
  `anthropic-messages-2026-11-30-arguments-split.sse` cut the tool arguments
  inside a JSON string, across three deltas; the assembled input is valid.
- `anthropic-messages-2026-11-30-arguments-invalid.sse` ends with an input that
  is not valid JSON.
- `anthropic-messages-2026-11-30-refusal.sse` and
  `anthropic-messages-2026-11-30-truncated.sse` carry the documented `refusal`
  and `max_tokens` stop reasons.
- `openai-error-2026-11-30.json` and `anthropic-error-2026-11-30.json` are
  bodies for refusing status lines. The transports classify a refusal by its
  status line only and never read these documents.

`provider_answer_tests.rs` runs every stream fixture through the real transport
on a loopback TLS server. A text probe declares no tool contract, so a tool
proposal is an invalid contract there; the split-argument fixtures are also
decoded with a `weather` contract, at every byte split.
