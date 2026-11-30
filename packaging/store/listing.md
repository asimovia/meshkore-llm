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

How to test: open the app, click its menu bar icon, turn on "Collaborate
on large models". The menu shows the machine's state; "Open pool
dashboard" opens the live network monitor.
