# Use the pool

Requests go through your own node: a running `hyverk-node` (see
[Join](join.md)) serves an OpenAI-compatible API on `127.0.0.1:17080`.
Lending is not required to use it.

Approved services without a node call the hub instead, with a key we
issue (no anonymous access):

```text
POST https://llm.meshkore.com/v1/chat/completions
Authorization: Bearer <key>
GET  https://llm.meshkore.com/v1/models
```

- Same OpenAI-compatible body as the node; `"stream": true` works.
- While no cluster serves, the answer is 503 `pool_unavailable` with
  `Retry-After`; nothing is queued while the pool is down.
- Requests wait in one queue (64 at most) and go out as engine slots free.
- A streamed request that was accepted answers `200` at once and sends
  `: keepalive` comment lines every 15 s while it waits for a slot or for
  its first token, so no proxy cuts it for being silent. If the pool then
  cannot serve it, the stream carries one `data: {"error": ...}` event.
  An accepted request is answered unless the caller hangs up; if its
  cluster fails before answering, another one takes it. A stream broken
  in the middle ends with an `error` event.
- Answers name the model by its catalog id (`qwen3.6-35b-a3b-q6`).
- Each key has a plan: our own systems are free and uncapped; other keys
  have a daily token quota (429 `insufficient_quota` past it, until
  00:00 UTC), at most 32 requests waiting and 4 running at once. Keys
  take turns in the queue. `GET /pool/v1/credits` with the key shows
  its usage. See [Credits](credits.md).
- Every answer carries `x-request-id`; quote it when reporting a problem.

## Open demo

For a demo stage the operator can open the front door to anyone for a
while, without a key:

```text
HYVERK_DEMO_OPEN_UNTIL=2026-12-01T18:00:00Z   # on the hub; RFC 3339
```

Until that time, a request **without** an `Authorization` header is
served as the `demo` key:

```bash
curl -s https://llm.meshkore.com/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{"messages":[{"role":"user","content":"Hello"}],"max_tokens":200}'
```

- 30 requests per address per hour (IPv6 counted by /64), one demo
  request running at a time, and the demo plan's daily quota for all
  visitors together. Internal keys are never held behind the demo.
- A wrong key is still refused; the demo is only for no key at all.
- At the set time the demo closes on its own. To close it at once,
  unset the variable (or set a past time) and restart the hub; clusters
  are adopted back after the restart.

## Endpoints

| Method | Path | |
|--------|------|-|
| POST | `/v1/chat/completions` | Chat, streaming with `"stream": true` |
| POST | `/v1/completions` | Plain text completion |
| GET | `/v1/models` | The model the pool serves now |
| GET | `/status` | This node: lending, budget, power pause, engine, pool state |

## Your balance

What this machine earned and spent: the app's menu ("Balance", "Open my
dashboard"), the page `https://llm.meshkore.com/node/<node id>`, or
`GET https://llm.meshkore.com/pool/v1/balance/<node id or mkw_...>` with no
key. Details in [Credits](credits.md#where-to-see-your-balance). Asking
through your own machine's loopback endpoint spends nothing.

## curl

```bash
curl -s http://127.0.0.1:17080/v1/chat/completions \
  -H 'content-type: application/json' \
  -d '{
    "messages": [{"role": "user", "content": "Write a haiku about shared GPUs."}],
    "max_tokens": 200
  }'
```

## OpenAI SDKs

Any client that takes a base URL works. The key is ignored but most SDKs
require one.

```python
from openai import OpenAI

client = OpenAI(base_url="http://127.0.0.1:17080/v1", api_key="unused")
model = client.models.list().data[0].id
reply = client.chat.completions.create(
    model=model,
    messages=[{"role": "user", "content": "Summarize RFC 6455 in five lines."}],
    stream=True,
)
for chunk in reply:
    print(chunk.choices[0].delta.content or "", end="", flush=True)
```

```javascript
import OpenAI from "openai";

const client = new OpenAI({ baseURL: "http://127.0.0.1:17080/v1", apiKey: "unused" });
const r = await client.chat.completions.create({
  model: (await client.models.list()).data[0].id,
  messages: [{ role: "user", content: "Name three uses of a layer split." }],
});
console.log(r.choices[0].message.content);
```

## Reasoning models

Models in the catalog may think before answering. To skip the thinking
pass on Qwen models, add
`"chat_template_kwargs": {"enable_thinking": false}` to the request body.

## Limits

- `max_tokens` is capped at 16384 and set to that when absent. Ask for less
  when you can: a long request holds one of the head's few parallel slots.
- Request bodies up to 8 MB.
- Up to 4 requests in flight per node toward the head; more wait in line on
  your own node.
- The context window is on `/v1/models` (`context_length`).

## When the pool is not serving

`503` with `Retry-After: 30` and the pool state in the body:

```json
{"error": {"message": "the pool is not serving a model right now", "type": "pool_unavailable"},
 "pool": {"state": "forming", "generation": 4, "members": 2, "nodes_online": 3}}
```

`forming` means a model is loading, often for a few minutes after the
machines change. `idle` means not enough memory is being lent yet: the
`waiting` object in `/pool/v1/status` names the model, the memory it
needs and the fewest machines it runs on.

## What the head machine sees

Your prompt and the answer are visible to the head machine (it runs the
engine) and pass through the hub. Requests to `llm.meshkore.com` run only on
machines MeshKore runs. Requests to your own node go to whatever copy
serves, which can be other volunteers' machines: that is not private. Add
`"privacy": "trusted"` to the body to use only MeshKore's machines (`503`
when none serves; it never falls back). Workers see
intermediate activations, which can often be turned back into text. Do not
send secrets. The threat model, what is guaranteed and what is not, is in
[Security](security.md).
