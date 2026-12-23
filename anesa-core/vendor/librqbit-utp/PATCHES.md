# Vendored `librqbit-utp` patch

This is `librqbit-utp` 0.7.0 from crates.io (Apache-2.0) with one change:

- `ringbuf` dependency floor raised from `0.4.7` to `0.5.2` to avoid
  RUSTSEC-2026-0293 (double free/UAF in `ringbuf` `Consumer::skip`/`clear` on
  panicking drop). The `librqbit-utp` source is unchanged.

Remove this patch once upstream `librqbit-utp` requires `ringbuf >= 0.5.2`.
