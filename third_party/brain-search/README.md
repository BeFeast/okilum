# Vendored brain-search

Source: [brain-gardener](https://git.oklabs.uk/BeFeast/brain-gardener),
`crates/brain-search` at `4fc81b62302bf958d450b67469fbb692dc8f74f0`.

The Rust sources are byte-for-byte copies. The manifest spells out
`edition = "2021"` and `license = "MIT"` from the upstream workspace.

Run `cd third_party/brain-search && sha256sum -c SHA256SUMS` from the Okilum root
to verify the manifest and sources. When updating the pin, copy the crate
from the new revision, reapply the two manifest substitutions and regenerate
the checksums with `sha256sum Cargo.toml src/*.rs > SHA256SUMS` in this directory.
