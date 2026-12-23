# Vendored `netlink-packet-utils` patch

This is `netlink-packet-utils` 0.5.2 from crates.io (MIT) with one change:

- The `paste` dependency is now an alias for the maintained drop-in fork
  `pastey` 0.1 (`paste = { package = "pastey", version = "0.1.0" }`), avoiding
  unmaintained-crate advisory RUSTSEC-2024-0436 while preserving the crate's
  re-exported macro API (`$crate::paste::item!`).

Remove this patch once `netdev`/`natpmp` resolve to `netlink-packet-utils` 0.6+
(which already uses `pastey`).
