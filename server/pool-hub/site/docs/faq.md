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

- **Step by step, in the browser.** Open
  [llm.meshkore.com/contribute](https://llm.meshkore.com/contribute): pick a
  nickname, install the app or run one command, and watch your machine join.
- **With a coding agent.** Give it this prompt: "Read
  https://llm.meshkore.com/llms.txt, install the MeshKore LLM node on this
  machine following docs/join.md, and join the pool with lending on."
- **From source.** `git clone https://github.com/asimovia/meshkore-llm`,
  then follow [join.md](join.md).
- **Desktop app.** macOS (Apple silicon) and Windows, from the links in
  [join.md](join.md). It starts lending on its own; "Turn Off" in the menu
  stops it.

## Do I need an account? What is public?

No account, no email, no password. At
[llm.meshkore.com/contribute](https://llm.meshkore.com/contribute) you pick
a nickname and, if you like, a picture. Your browser makes a key pair, your
**wallet**. Its public half (`mkw_...`) names you; the secret half never
leaves your browser and the backup file you keep. Your machine earns
credits into the wallet, and the contributors list shows you under your
nickname.

What is public, on the monitor and through the API:

- your nickname and picture (the picture only once a machine of yours has
  connected; until then a drawn face stands in);
- your wallet's public id;
- each machine's alias (`node-` and six characters of its key, never its
  host name), its system and its chip, and whether it is online;
- credits earned and used, tokens served, and time lending over the last
  30 days, counted per day. "Credits used" is public too: it shows how much
  you asked the pool, never what.

What stays private: your IP address (the hub uses it for rate limits and
never publishes it or anything derived from it), your host name, and every
prompt and answer (the pool keeps none, see "Is my data stored?").

- **Stay anonymous.** Use a nickname that is not your name, and no photo.
  The drawn face is fine.
- **Change or delete.** Come back to /contribute in the same browser (or
  load your backup file) to edit your profile or delete it. Deleting removes
  the nickname and picture; the wallet's anonymous credit counts stay in the
  ledger.
- **Lose the secret, lose the wallet.** There is no recovery. Your machines
  keep lending; make a new wallet and point them at it.
- **No profile at all.** A machine without a wallet profile shows up as
  "Anonymous" with a drawn face.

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

A copy of the model needs a certain amount of memory, lent by at least two
machines. Until that much is lent, nothing is served. The dashboard says
"waiting for machines" and shows what is missing, and each new machine
brings the pool closer.

## Why isn't every machine serving?

The pool runs a model on the fewest machines that hold it. When those
machines already hold the whole model, the others wait as a reserve. They
stay connected and take over when a member leaves. The dashboard's
machines table says why each one waits:

- reserve: the running copy does not need it;
- waiting for machines;
- waiting for a place;
- needs disk;
- collaboration off;
- left out for a while after breaking copies.

## Would more machines make it faster?

Not for a single answer. The model is split by layers, and every word goes
through every machine of the copy in turn. Each extra machine adds a network
hop, and the copy runs at the pace of its slowest machine: the one with the
slowest memory, or the one on Wi-Fi. More machines help in two other ways:

- **A larger model.** Five to ten machines together can run a model none
  of them could hold. It is slower per word, but smarter.
- **More people at once.** When requests queue up, the pool starts another
  copy side by side, so more people are served in parallel.

## What happens when a machine leaves?

- If the rest of the copy still has room, a reserve machine takes its
  place.
- If no reserve has room, the pool steps down to a smaller model that fits
  the machines left.
- It goes back up once enough memory returns. To avoid reloading the model
  over every brief connection, it waits a few minutes before it does.
- While at least two machines lend, the pool serves something.

## Why does a small computer rarely join the big model?

A copy is only as fast as its slowest member. A machine with little memory,
or one on Wi-Fi, is kept out of the big copy while it would slow the copy
down. It waits as a reserve, or runs a smaller model, until it helps.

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
