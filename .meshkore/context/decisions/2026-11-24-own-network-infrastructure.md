# 2026-11-24 — The pool runs on our own network infrastructure

**Decision.** Everything a pool machine talks to is ours: the
hub, the relay, the model mirror. No third-party relay, address lookup or
model registry is needed to serve. Machines connect over the internet;
the work goes into making that path fast, not into LAN shortcuts.

**Consequences.**

- iroh stays as the QUIC/p2p library, with our relay on the hub's host
  and no number 0 services (POOL27). Direct paths are used when two
  machines can reach each other.
- The model source order stays as decided on 2026-11-22 (our mirror, our
  r2.dev URL, upstream) for ordinary machines. A machine on a network
  that allows only our domain sets `own_sources_only`; a network refusal
  is never retried (POOL27).

Supersedes the use of number 0's relays and address lookup from POOL20.
