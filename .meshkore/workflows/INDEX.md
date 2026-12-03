# Workflows

Reusable runbooks. Spec: https://meshkore.com/standard#14-workflows

| Id | File | Purpose |
|---|---|---|
| W1 | [W1-release-and-deploy.md](W1-release-and-deploy.md) | The pool's release workflow: objective gate, tests, node app (macOS, Windows, headless), canary, signed manifest, official stores, Join page and links, public-repo check, hub deploy, live check of a clean install |

Run logs under `log/` stay on the machine (gitignored).
