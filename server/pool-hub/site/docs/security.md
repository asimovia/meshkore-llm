# Security

The pool is open: anyone can run a node. The design assumes some nodes are
hostile and some callers want free compute. This page says plainly what is
guaranteed, what is only made harder, and what cannot be solved on
machines we do not control.

## The short version

**Who sees your prompt depends on how you ask.**

- **Through `llm.meshkore.com`** (an API key, Try it, the network as an
  agent): only copies made entirely of machines MeshKore runs take these
  requests, and volunteers' machines are never placed in those copies
  (a trust list compiled into the hub). Our head machine and our hub
  see the prompt in clear text while they serve it; neither stores it.
- **Through your own node** (`127.0.0.1:17080`): the request goes to a copy
  the pool chose, which can be made of other volunteers' machines. **That
  is not private.** Add `"privacy": "trusted"` to the request body (node 0.1.36 and later) and the
  node only uses a copy made entirely of machines MeshKore runs, or
  answers `503` when none serves; it never falls back to strangers.

On a volunteer's machine, the head sees your prompt and the answer in its
memory. A hostile owner can read them, keep them, or change the answer. No
software on that machine can stop its owner; only hardware attestation (a
TEE such as confidential-computing GPUs) could, and ordinary home machines
do not have it. Without `"privacy": "trusted"`, do not send the open pool
anything you would not post publicly.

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
- **Updates are signed, and only newer ones install.** See
  [Updates](#updates): two keys, both built into what you installed, and
  no path takes an older version.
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
- **Traffic through the hub.** When two machines of a copy can reach each
  other, the head talks to the worker over a direct QUIC link keyed by both
  machines' keys: end to end, even through our relay. Otherwise the link
  goes through the hub over TLS. From node 0.1.39, when both machines of
  such a link run 0.1.39 or later, the link opens with a Noise `IK`
  handshake keyed by each node's identity, and the hub only copies
  ciphertext: a hub that relays honestly cannot read the bytes, and a
  changed, dropped or replayed frame ends the link. The dialer checks it
  reached the node it dialed; the other side checks the dialer is the node
  the hub named. This covers the head's links to its workers and a node's
  own requests to its head (POOL65). Links with an older node stay TLS to
  the hub, and the hub relays them in clear.
  Limits: the hub still decides which machines form a copy and tells each
  node whether its peer speaks end to end, so a hub that is itself
  compromised could pick the peers or turn encryption off for a link.
  This protects against reading by the relay, not against an active,
  hostile hub.

### Not solvable without hardware attestation

- The head reads the prompt and the answer in its RAM.
- Any machine in a copy can log what passes through it, or run a modified
  node that does.
- A machine can lie about what hardware it has or what it ran, and can
  only be caught by checking its output (above), not prevented.

What we offer instead is a choice: the **trusted tier** (above), served
only by machines we run or admit after review. The front door always uses
it; a node's own requests use it with `"privacy": "trusted"`. The open pool
stays open, and documented as not private.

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

## What the hub can make your machine do

The hub talks to your node over one TLS connection to llm.meshkore.com,
opened by the node. From node 0.1.37, every order on it is signed with the
hub's key (built into the node), names your machine and that connection,
carries a counter and expires after five minutes. Anything unsigned,
signed with another key, for another machine, repeated or late is refused.
Someone who reaches your connection cannot order anything.

The complete list of orders:

| Order | What your node does | Limits |
|---|---|---|
| Assign | Serve a share of a model, as head or worker | The model must be in the catalog built into your node, file by file (name, size, sha256). The hub names a model, never a file or a URL |
| Prefetch | Download a catalog model ahead of time | From data.meshkore.com only, checked by sha256, within your disk cap. A download staged ahead never removes what is on disk |
| Release | Stop the engine of a copy and free its memory | |
| Link | Accept a link from another member of your copy | Only from that copy's head, for that copy |
| Update lease | Restart into an update you already downloaded and verified | Updates come only signed with the release key (see below) |

There is nothing else: no shell, no command, no path, no URL, no
executable. The engines (llama.cpp) ship inside the signed app and its
signed updates, pinned by sha256; the node never installs other software.
Your settings (memory, disk, pause, on or off) are yours: the hub cannot
change them.

What your node tells the hub, once a minute and on each change: version,
state and why, role and copy, memory lent and free, disk used, cap and
free, the models and shard pieces on disk and whether they were checked,
download progress, tokens per second, uptime, operating system and
accelerator, and the engine log's last lines with your home folder written
`~`. Never a prompt, an answer or your files. Your machine's page shows all
of it except the log lines, which only the operators see.

## Updates

The code is public; the signing keys are not. Anyone can read how a release
is built and checked, but only a release signed with our private keys
installs. Being open source changes nothing about that: the security rests
on the secrecy of two private keys, never on the code being hidden.

| Path | Signature checked | Key, built in | Older version |
|---|---|---|---|
| App self-update (Mac, Windows) | Tauri updater, minisign over each archive | the updater public key in the app | refused (only a newer version installs) |
| Headless node self-update (`hyverk-node`, Linux, Mac, Windows) | Ed25519 over `manifest.json`, then size and sha256 of each package | `/release-key.pub` in the binary | refused |
| `install.sh` (Linux, Mac) | Ed25519 over the manifest (OpenSSL 3 or Python), size and sha256 of the package | `/release-key.pub`, written into the script | refused unless you set `HYVERK_ALLOW_DOWNGRADE=1` |
| `install.ps1` (Windows) | Ed25519 over the manifest, size and sha256 of the package | the same key | refused unless you set `HYVERK_ALLOW_DOWNGRADE=1` |
| Download from `/get` | the operating system's check (below) | | |

An unsigned or badly signed manifest is refused everywhere; so is a
package whose size or sha256 differs from the signed manifest, and any
download outside `data.meshkore.com`.

Operating system signatures, on top of ours:

- **macOS**: the app, the dmg and the node package are signed with our
  Apple Developer ID and notarized by Apple; `install.sh` checks the Team ID.
- **Windows**: the Microsoft Store build is signed by Microsoft. The
  direct installer and the node package carry no Authenticode signature
  yet, so Windows SmartScreen warns on first run. Our own Ed25519 and
  minisign checks still apply to every update.

The private keys live offline on the release machine, never in this
repository and never in CI: CI builds the packages, and the signing,
of the manifest and of the update archives, happens on that machine.

## Known gaps

Open now, each with its roadmap task:

- **Privacy.** See the threat model: the head always sees clear text.
  End-to-end links (POOL65, node 0.1.39) take the hub out of a node's own
  requests and of relayed head-to-worker links; the front door and the
  Try it page still reach the head through the hub, which then reads the
  request. Nothing removes the head except the trusted tier or your own
  machines.
- **Honest compute.** No result is verified yet (POOL66).
- **Many identities.** Keys are free; limits slow farming, verification
  (POOL66) closes it.
- **Node hardening.** An audit that no node path writes prompts or answers
  to disk, never executes model output and bounds every input is done
  (POOL68). From node 0.1.39 on Windows, each engine runs in a job object
  that allows one process only (it cannot start a shell or another
  program), dies with the node, and has no access to the clipboard,
  desktop or system settings. Sandboxes for macOS and Linux come next.
- **Updates.**
  - Windows packages have no Authenticode signature yet (a code-signing
    certificate is pending). The Store build is not affected.
  - Manifests carry no expiry. A mirror could keep serving an old, valid
    one and hold updates back, though it can never roll a machine back.
  - On a Mac with neither OpenSSL 3 nor Python, `install.sh` falls back
    to Apple's signature and Team ID check (POOL70).
- **Single hub.** The hub is one process. If it is down, the pool is down;
  nodes reconnect with backoff when it returns.

## Reporting

Open an issue on <https://github.com/asimovia/meshkore-llm>. For
something exploitable, ask there for a private channel first and leave the
details out of the public issue.
