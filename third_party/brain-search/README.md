# Vendored brain-search

Source: [brain-gardener](https://git.oklabs.uk/BeFeast/brain-gardener),
`crates/brain-search` at `bf9e193e78b820c138c4411918de3533cdaf7bdb`.

The Rust sources are byte-for-byte copies. The manifest spells out
`edition = "2021"` and `license = "MIT"` from the upstream workspace.

Run `cd third_party/brain-search && sha256sum -c SHA256SUMS` from the Okilum root
to verify the manifest and sources. When updating the pin, copy the crate
from the new revision, reapply the two manifest substitutions and regenerate
the checksums with `sha256sum Cargo.toml examples/*.rs src/*.rs > SHA256SUMS` in this directory.
