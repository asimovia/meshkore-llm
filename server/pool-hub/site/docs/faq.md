# FAQ

## What is this?

MeshKore LLM is a collaborative pool. Machines lend part of their memory,
and together they serve one open-weights model that none of them could hold
alone. The hub at llm.meshkore.com plans the split and carries the traffic
between machines. It serves Qwen3.6 35B-A3B (Q6_K), about 34 GB with its
cache, and every copy runs on at least two machines, ideally three, so no
machine lends more than it can spare without swapping. The Q8_0 of the same
model comes back once three or four machines stay online. The pool never falls back to a smaller model that
you could run alone.

## How do I join?

Pick one of these:

- **With a coding agent.** Give it this prompt: "Read
  https://llm.meshkore.com/llms.txt, install the MeshKore LLM node on this
  machine following docs/join.md, and join the pool with lending on."
- **From source.** `git clone https://github.com/asimovia/meshkore-llm`,
  then follow [join.md](join.md).
- **Desktop app.** macOS (Apple silicon) and Windows, from the links in
  [join.md](join.md). Lending stays off until you switch it on in the menu.

## How much of my machine does it take?

Half of its memory by default: unified memory on a Mac, VRAM on a GPU. You
can set anything from 10% to 90%. The engines run at low priority, and you
can pause lending at any time without stopping the node.

## Will it drain my laptop battery?

No. By default the node stops lending while the computer runs on battery,
frees the memory, and lends again 30 seconds after it is plugged back in.
You can turn that off in the app menu ("Pause on battery") if you want to
lend on battery anyway. Low Power Mode alone does not pause it, since a
plugged-in computer is not draining its battery; tick "Pause in Low Power
Mode" in the menu if you want that too.

## How do I use the model?

Through your own node. It serves an OpenAI-compatible endpoint on
`http://127.0.0.1:17080/v1/chat/completions`. See [use.md](use.md).
Approved services without a node use `https://llm.meshkore.com/v1/chat/completions`
with a key we issue; there is no anonymous API. The
[try-it page](https://llm.meshkore.com/try) is a rate-limited demonstration.

## Is my data stored?

No. The hub and the nodes keep no prompts and no answers, and they log
neither. Answers stream back, and keeping the conversation is up to you.
However, the head machine and the hub see the text in transit, and the
other machines see intermediate activations. Do not send private data to
the open pool. See [security.md](security.md).

## Why is the pool waiting?

The model needs about 34 GB lent by at least two machines. Until that much
is lent, nothing is served, and the dashboard says "waiting for machines"
with what is missing. Each new machine brings the pool closer.

## How are machines grouped?

Each cluster runs one copy of the model on the fewest machines that fit it,
never fewer than two. The plan:

- Grow that cluster until there is room for a second copy of the model,
  then split into two clusters that each serve it.
- Requests go to the one with free capacity.
- A larger model comes only once enough clusters exist to run it with
  replication.

## Do I need open ports or a public IP?

No. Every connection goes out from your machine to the hub over TLS. Nodes
behind NAT, on different networks, work as they are.

The model traffic between the machines of a cluster also goes through the
hub, our own server, unless two machines can reach each other directly. No
third-party relay or lookup service is involved.

## What do I get for lending?

Nothing is earned or charged yet. Credits will be proportional to the
tokens a machine helps produce; see [credits.md](credits.md).

## How do I leave?

Quit the app, or stop `hyverk-node`. The engines stop with it. Delete
`~/.hyverk` to remove the identity key and the downloaded model.
