# Source releases

[Release-plz](../release-plz.toml) versions the driver and reference
adapter together from the root Cargo manifest and Git tags. Releases
contain source only. Build and sign modules on the target system.
The Rust package stays unpublished on crates.io.

## Repository setup

For `cylewitruk/linux-thunderbolt-rdma`, use `main` and enable **Allow GitHub Actions
to create and approve pull requests** in the repository's Actions settings.
The workflows use the built-in token. No signing key or registry token
belongs in CI.

## Release process

1. Use Conventional Commits. The [main workflow](../.github/workflows/release-plz.yml)
   runs [CI](../.github/workflows/ci.yml) and maintains a draft release
   PR with the proposed version and changelog. The first release starts
   at the manifest version. Include `[skip release]` in the push
   head commit message to run CI alone, as for the initial import.
2. Review the changelog and check ioctl, framing and kernel compatibility
   manually. Run CI on the PR branch from the Actions tab if the bot's
   push did not trigger it. Hosted jobs compile both modules without
   loading them. Run the [signed loopback test](../README.md#test-without-a-cable)
   on Linux and record the hardware tested for any interoperability claims.
3. Mark the PR ready and merge it. After CI passes on the merge, the
   workflow creates a `vX.Y.Z` tag and GitHub prerelease. Check the source
   archive includes `kernel/`, `scripts/`, `tests/` and `Cargo.lock`.
   Confirm the tag exists before merging further changes to main.
