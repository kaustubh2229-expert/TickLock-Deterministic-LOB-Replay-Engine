# Software bill of materials

The authoritative machine-readable dependency graph is generated from `Cargo.lock`:

```powershell
cargo metadata --format-version 1 --locked > metadata.json
```

For a handover archive, transform that metadata into SPDX or CycloneDX with an approved SBOM tool, include the exact tool version, and attach registry checksums and license evidence. No generated SPDX/CycloneDX artifact is asserted here because no SBOM tool output was present in the checkout and inventing one would be misleading.

