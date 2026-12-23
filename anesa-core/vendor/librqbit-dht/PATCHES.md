# Vendored `librqbit-dht` patch

This is `librqbit-dht` 9.1.0 from crates.io (Apache-2.0) with one change:

- Replaced `chrono::DateTime<Utc>` with `std::time::SystemTime` in the peer
  store and dropped the `chrono` dependency to avoid the unmaintained-crate
  advisory RUSTSEC-2026-0543. DHT is disabled at runtime in AnimeTV, and the
  stored timestamp is not used for any routing or expiration logic.

Remove this patch once upstream `librqbit-dht` drops `chrono`.
