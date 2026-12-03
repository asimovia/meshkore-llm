---
title: "Legacy private archive"
category: ops
updated: 2026-08-16
owner: hyverk-lead
status: active
---

> Archived 2026-11-27: note about the encrypted private-notes tarball from before the MeshKore Standard; nothing current depends on it.


# Legacy private archive

The old private notes tree was git-crypt encrypted. It was removed from the working tree when this repo adopted the MeshKore Standard.

A **ciphertext** tarball is kept locally (gitignored) at:

`.meshkore/_archive/*-encrypted-*.tar.gz`

Core developers with the historical git-crypt key can unlock that archive offline and migrate any remaining notes into `.meshkore/docs/` or `.meshkore/credentials/`. Public contributors do not need it.

