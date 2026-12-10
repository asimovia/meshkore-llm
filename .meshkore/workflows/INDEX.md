# Workflows

Reusable runbooks. Spec: https://meshkore.com/standard#14-workflows

| Id | File | Purpose |
|---|---|---|
| W1 | [W1-release-and-deploy.md](W1-release-and-deploy.md) | The pool's release workflow: objective gate, tests, node app (macOS, Windows, headless), canary, signed manifest, official stores, Join page and links, public-repo check, hub deploy, live check of a clean install |
| W2 | [W2-pool-health-check.md](W2-pool-health-check.md) | "Verify everything works": `scripts/pool-check.py`, our machines vs guests, versions and how each install updates, symptoms → cause → fix, report |

Run logs under `log/` stay on the machine (gitignored).
