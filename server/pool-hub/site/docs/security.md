# Security

The pool is open: anyone can run a node. The design assumes some nodes are
hostile and some callers want free compute. This page says plainly what is
guaranteed, what is only made harder, and what cannot be solved on
machines we do not control.

## The short version

**The open pool is not private.** The machine that runs your request (the
head) sees your prompt and the answer in clear text, in its memory. A
hostile owner can read it, keep it, or change the answer. No software on
that machine can stop its owner; only hardware attestation (a TEE such as
confidential-computing GPUs) could, and ordinary home machines do not have
it. Do not send the open pool anything you would not post publicly.

For sensitive work, run your own node and ask through its loopback
endpoint with your own machines in the copy, or wait for the trusted tier
below.

## Threat model

### Guaranteed (by cryptography or by our own code)

- **Nobody can be another machine.** A node is an Ed25519 key; every call
  it makes is signed, timestamped and single-use (details below).
- **Nobody can make your machine run arbitrary code or files.** A node
  runs only models from its built-in catalog, checked by size and sha256,
  and only the llama.cpp build its release names, checked by sha256. The hub
  names a model; it cannot hand a node a file.
- **Nothing on your machine listens on the internet.** The engines and the
  local API bind to loopback; all traffic goes out through links your node
  opens.
- **Updates are signed.** The app and the node only install releases signed
  with the release key (`/release-key.pub`).
- **The pool keeps no prompts or answers.** The hub logs request sizes and
  token counts, never content. The Try it page stores nothing. Balances and
  history pages hold counts only.

### Mitigated (made harder, not impossible)

- **A worker sees activations, not text.** Workers hold a range of layers
  and receive the hidden states between them. That is not the prompt, but
  research shows early-layer activations can often be turned back into
  text: treat a worker as able to read too.
- **Wrong or slow answers.** A hostile head or worker can return garbage
  or alter its share of the model. Today the hub benches machines that
  stall or break copies. Planned: the hub replays a sample of requests on
  trusted machines and compares the tokens; a mismatch quarantines the
  machine and forfeits its unchecked credits (POOL66).
- **Free identities (sybils).** Keys cost nothing. Per-address limits,
  welcome packages once per network, and credits earned only by serving
  limit the damage. Earnings that only count after checks pass (POOL66)
  will close most of the rest.
- **Traffic through the hub.** Each link is TLS between a node and the hub,
  so the network cannot read it, but the hub relays clear bytes. Planned:
  end-to-end encryption between the two nodes of a link and from caller
  to head (Noise, keys derived from each node's identity), so the hub only
  copies ciphertext (POOL65).

### Not solvable without hardware attestation

- The head reads the prompt and the answer in its RAM.
- Any machine in a copy can log what passes through it, or run a modified
  node that does.
- A machine can lie about what hardware it has or what it ran, and can
  only be caught by checking its output (above), not prevented.

What we will offer instead is a choice: a **trusted tier**
(`"privacy": "trusted"` in a request) served only by machines we run or
admit after review, for callers who need it (POOL67). The open pool stays
open, and documented as not private.

## Identity

- A node is an Ed25519 key pair created on first run. The node id is the
  public key. No accounts, no email, nothing to steal from a database.
- Joining: the hub sends a random challenge; the node signs it. A node
  cannot claim another's id without its private key.
- Every HTTP call to the hub (route lookups, links) carries a signature over
  method, path with query, timestamp, a random nonce and the body hash.
  Timestamps outside two minutes are refused, and the hub remembers nonces,
  so a captured request cannot be replayed.
- Only nodes with an open, admitted session can look up the route or open
  links. A key that is not connected right now gets `403`.

## Nothing listens on the internet

- `llama-server` and `ggml-rpc-server` bind to `127.0.0.1`. The local API
  on port 17080 also binds to loopback, and refuses requests whose `Host`
  or `Origin` is not loopback, so a web page cannot reach it through the
  browser.
- Nodes talk to each other only through links: each side opens a TLS
  WebSocket to the hub, which pairs them and copies bytes. Home routers
  need no open ports.
- `direct` transport is an explicit opt-in on both ends, for trusted LANs.

## Links are authorized per generation

The hub knows the current plan and allows only:

- RPC links from the head to a member of the same generation.
- API links from any running node to the current head, never from the head
  to itself.

Anything else gets `403`: a worker cannot drive another worker's engine, an
outsider cannot open a link at all, and a link for an old generation is
refused. The node accepting a link checks role and generation again before
touching its engine.

## The head is the only gate to the model

- The engine API key is generated on the head and never leaves it. Requests
  from links and from the head's own owner go through the same gate.
- Only the two completion endpoints are served. Everything else returns
  `404`, so no one can reach llama.cpp's slot, props or metrics endpoints
  from outside.
- `max_tokens` is capped at 16384 and set when missing; bodies are limited
  to 8 MB.

## Abuse limits

| Limit | Value |
|-------|-------|
| Nodes per IP address | 8 |
| Nodes in the pool | 5000 |
| Link opens per node | 2 per second, bursts of 40 |
| API links open per node | 4 |
| Control message size | 64 KiB |
| Link frame size | 4 MiB |
| Hello fields | name 1 to 48 printable characters, 64 cached models at most |

## Models

The hub names a model by catalog id. Each node checks it against its own
built-in catalog and only runs files it knows, with size and sha256
checked. A hub cannot make a node download or run an arbitrary file.

## Known gaps

Open now, each with its roadmap task:

- **Privacy.** See the threat model: the head and the hub see clear text
  today. End-to-end links (POOL65) remove the hub; nothing removes the
  head except the trusted tier (POOL67) or your own machines.
- **Honest compute.** No result is verified yet (POOL66).
- **Many identities.** Keys are free; limits slow farming, verification
  (POOL66) closes it.
- **Node hardening.** An audit that no node path writes prompts or answers
  to disk, never executes model output and bounds every input is under way
  (POOL68); a sandbox around llama-server comes after.
- **Single hub.** The hub is one process. If it is down, the pool is down;
  nodes reconnect with backoff when it returns.

## Reporting

Open an issue on <https://github.com/asimovia/meshkore-llm>. For
something exploitable, ask there for a private channel first and leave the
details out of the public issue.
