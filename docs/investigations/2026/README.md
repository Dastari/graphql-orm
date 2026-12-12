---
title: 2026 investigations index
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-11
review_by: 2027-02-01
supersedes: []
---

# 2026 investigations

- [GraphQL ORM Router 0.1.0 source distribution review](router-source-distribution-review.md) (archived)
- [GraphQL ORM Router 0.1.1 source distribution review](router-0.1.1-source-distribution-review.md) (archived)
- [Storage streaming and range boundary](storage-streaming-range-boundary.md)

## Compressed evidence

The four router 0.1.x CycloneDX inventories under [`evidence/`](evidence/) are
stored as `*.cdx.json.gz`, produced with `gzip -n -9` (no embedded name or
timestamp, so the bytes are reproducible). Each review records the SHA-256 of
the **uncompressed** inventory, and [`evidence/SHA256SUMS`](evidence/SHA256SUMS)
lists the same values in `sha256sum` format. To verify, from `evidence/`:

```sh
while read -r sum name; do
  [ "$(gzip -dc "$name.gz" | sha256sum | cut -d' ' -f1)" = "$sum" ] && echo "ok  $name" || echo "BAD $name"
done < SHA256SUMS
```

To restore a readable copy, run `gzip -dc <name>.gz > <name>`.
