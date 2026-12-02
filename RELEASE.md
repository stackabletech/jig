# Releasing jig

A release is a signed tag `jig-X.Y.Z` on `main`.
Pushing it runs [`.github/workflows/release.yml`](.github/workflows/release.yml), which publishes the binaries, the image and the GitHub release.

## Before the tag

Open a pull request that does three things:

1. Set `version` under `[workspace.package]` in `Cargo.toml` to `X.Y.Z`, and run `cargo update --workspace` so `Cargo.lock` follows.
2. In `CHANGELOG.md`, rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD` with the day the tag is pushed, and add an empty `## [Unreleased]` above it.
   That section becomes the release notes, and the workflow refuses a tag without one.
3. Replace the previous version in the install instructions of `README.md` and in the examples of `docs/operations.md`.

Merge it, then tag the merge commit:

```bash
git switch main && git pull --ff-only
git tag --sign jig-X.Y.Z --message "jig X.Y.Z"
git push origin jig-X.Y.Z
```

A version with a suffix, such as `jig-0.2.0-rc.1`, becomes a pre-release and never the latest release.
Its CHANGELOG section is `## [0.2.0-rc.1]`.

## What the workflow does

- It refuses the tag when `Cargo.toml` names another version, when `CHANGELOG.md` has no section for it, or when `rust-toolchain.toml`, the workflow's `RUST_TOOLCHAIN_VERSION` and the Dockerfile's `RUST_IMAGE` name different toolchains.
- It drafts the GitHub release with the CHANGELOG section as its notes.
- It builds `jig-<target>` for `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin` and `aarch64-apple-darwin`, and uploads each with a `.sha256` and a CycloneDX SBOM (`.cdx.xml`).
- It builds the image from `docker/Dockerfile` on an amd64 and an arm64 runner, pushes `oci.stackable.tech/sdp/jig:X.Y.Z` with both architectures, and signs it with cosign, keyless, through `stackabletech/actions`.
  The push uses the organisation secret `HARBOR_ROBOT_SDP_GITHUB_ACTION_BUILD_SECRET`, the same one the operators publish with.
- Once every binary and the image are published, it publishes the draft as the latest release.

## After the workflow

- The release page lists 12 assets: four binaries, four `.sha256` and four `.cdx.xml`.
- A binary runs and names the version:

  ```bash
  gh release download jig-X.Y.Z --repo stackabletech/jig --pattern 'jig-x86_64-unknown-linux-musl*'
  sha256sum -c jig-x86_64-unknown-linux-musl.sha256
  chmod +x jig-x86_64-unknown-linux-musl && ./jig-x86_64-unknown-linux-musl --version
  ```

- The image runs and its signature verifies:

  ```bash
  docker run --rm oci.stackable.tech/sdp/jig:X.Y.Z --version
  cosign verify oci.stackable.tech/sdp/jig:X.Y.Z \
    --certificate-identity-regexp '^https://github\.com/stackabletech/jig/\.github/workflows/release\.yml@refs/tags/jig-X\.Y\.Z$' \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
  ```

## A failed run

The release stays a draft until every job has passed, so nobody downloads a partial one.
A job that failed for a reason outside the code, such as a runner or registry outage, is retried with "Re-run failed jobs".
Re-running the whole workflow fails, because the draft release exists already.
For a failure in the code, fix the cause on `main`, delete the draft release and the tag, and tag again:

```bash
gh release delete jig-X.Y.Z --repo stackabletech/jig --yes
git push origin :refs/tags/jig-X.Y.Z && git tag --delete jig-X.Y.Z
```

An image the failed run already pushed is overwritten by the next run's push of the same tag.
