# Store listing: MeshKore LLM (Mac App Store, Microsoft Store)

The operator approves this text before anything is submitted for review.

## Name and subtitle

- Name: MeshKore LLM
- Subtitle (30 characters): Run large AI models together

## Description

MeshKore LLM lets your computer collaborate with other computers to run
large language models: models too big for any single machine.

When you turn on "Collaborate on large models", your computer joins a
group of machines that each hold part of one open-weights language model.
Together they answer requests from the people who use the network. You
choose how much memory it may use, and you can switch it off at any time
from the menu bar.

- Off until you turn it on.
- Pauses on battery and in Low Power Mode (on by default).
- You choose the memory it may use (25 % to 90 %), shown in the menu.
- Quitting the app stops everything; nothing keeps running.
- A live network monitor shows which model runs and on how many machines.
- No account, no email, no sign-up.

Models are open-weights language models downloaded from our own servers
and verified by checksum before use.

## Keywords

llm, ai, language model, local ai, distributed, inference, open source, qwen

## Category

Developer Tools (secondary: Utilities)

## URLs

- Support: https://llm.meshkore.com/docs/faq.md
- Marketing: https://meshkore.com/llm
- Privacy policy: https://meshkore.com/privacy

## Notes for the reviewer

MeshKore LLM is a menu bar app for collaborative inference of open-weights
language models.

What it does, in full:

- A bundled helper (the MeshKore node) runs llama.cpp inference engines
  that are also bundled in the app. Everything runs inside the app's
  sandbox; the helpers inherit it.
- When the user turns on "Collaborate on large models" (off by default),
  the Mac holds part of one large model together with other machines in
  the network and processes inference requests from other users of the
  network. The menu says this in one line under the switch.
- The user chooses how much memory it may use. It pauses on battery and in
  Low Power Mode by default. Quitting the app stops the helper and the
  engines.
- Network use: outbound connections to our coordinator
  (llm.meshkore.com) and to the other machines of the same group; a local
  API on 127.0.0.1 only.
- The app downloads model weights (data files, several GB) from
  data.meshkore.com, verified by SHA-256. It does not download or run
  executable code; the engines are part of the reviewed bundle.
- There is no account, no payment and no cryptocurrency.

Why the app has com.apple.security.network.server: the "Collaborate on
large models" feature needs to accept connections from other machines.
When this Mac holds part of a model, the bundled llama.cpp worker
(ggml-rpc-server) listens on TCP port 50052, so the machine that runs the
model (the "head") can send it work. It listens on the Mac's local network
address when the two machines can reach each other directly, and on
127.0.0.1 otherwise, in which case the node's encrypted peer-to-peer
endpoint (QUIC over UDP, authenticated by each machine's key) accepts the
head's connection and forwards it. The worker runs only while this Mac
holds part of a model: with the feature off (the default) or the Mac
paused, nothing accepts connections from other machines, and the app's
local API is on 127.0.0.1 only. To verify: turn the feature on, wait until
the menu shows the Mac taking part, and run `lsof -iTCP -sTCP:LISTEN -n -P`
and `lsof -iUDP -n -P` in Terminal: ggml-rpc-server on port 50052 and the
helper's UDP sockets appear; turn the feature off and the worker is gone.

How to test: open the app, click its menu bar icon, turn on "Collaborate
on large models". The menu shows the machine's state; "Open pool
dashboard" opens the live network monitor.

## Microsoft Store (0.1.35, store build)

Product ID 9NSV15PZ1D29, identity Asimovia.MeshKoreLLM, publisher Asimovia.
Price: free. Markets: all. Category: Developer tools. Privacy policy:
https://meshkore.com/privacy.

### Description

MeshKore LLM lets your computer collaborate with other computers to run
large language models: models too big for any single machine.

When you turn it on, your PC joins a group of machines that each hold part
of one open-weights language model. Together they answer requests from the
people who use the network. You choose how much memory it may use, and you
can turn it off at any time from the system tray.

- Off until you turn it on: click the tray icon, then "Turn On".
- The tray icon shows the state: gray while off or paused, blue while on,
  red when something needs you (for example, not enough disk for the
  model), and the menu says what.
- Pauses on battery (on by default) and in battery saver (optional).
- You choose the memory it may use (25 % to 90 %).
- Quitting the app stops everything; nothing keeps running.
- A live network monitor shows which model runs and on how many machines.
- No account, no email, no sign-up.

Models are open-weights language models downloaded from our own servers
and verified by checksum before use.

### Short description

Run large AI models together with other computers. Off until you turn it on.

### What's new in this version

First Microsoft Store release.

### Notes for certification

MeshKore LLM is a system tray app for collaborative inference of
open-weights language models.

- A bundled helper (the MeshKore node) runs llama.cpp inference engines that
  are also bundled in the package. It does not download or run executable
  code: the engines are part of the submitted package.
- Off by default. When the user clicks "Turn On" in the tray menu, the PC
  holds part of one large model together with other machines in the
  network and processes inference requests from other users of the network.
  The menu says this in one line under the switch.
- The user chooses how much memory it may use. It pauses on battery by
  default. Quitting the app stops the helper and the engines.
- Network use: outbound connections to our coordinator (llm.meshkore.com)
  and to the other machines of the same group; a local API on 127.0.0.1
  only.
- Model weights (data files, several GB) come from data.meshkore.com,
  verified by SHA-256.
- No account, no payment, no cryptocurrency, no ads.

How to test: start the app, click its tray icon, then "Turn On". The menu
shows the machine's state; "Open pool dashboard" opens the live network
monitor. A GPU with 4 GB or more is needed to take part; without one the
app still runs and shows its state.
