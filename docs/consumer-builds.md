# Building GPUI Fast consumers

ByteLab GPUI, the Vault GUI demo, and ByteLab Manager use published GPUI Fast
0.1.17 and GPUI Kit 0.10.0, with two local backend replacements. Keep these
repositories under one parent directory with these exact names:

```text
Developer/
├── orange-gpui/
│   ├── compat/orange-linux/Cargo.toml
│   ├── compat/orange-wgpu/Cargo.toml
│   └── crates/                 # sources used by both compatibility manifests
├── ByteLab/
│   ├── gpui/
│   └── vault/
└── ByteLabManager/
```

Use the complete fork checkout containing the consumer's required Linux and
renderer changes; copying only `compat/` is insufficient. The current development
branch is `orange-linux`. A branch name alone is not a reproducible revision.

Cargo applies patches only from the root of the workspace being built. Both
ByteLab workspaces therefore have these entries:

```toml
[patch.crates-io]
gpui-fast-linux = { path = "../../orange-gpui/compat/orange-linux" }
gpui-fast-wgpu = { path = "../../orange-gpui/compat/orange-wgpu" }
```

Manager uses the same entries with `../orange-gpui/` instead. An application
that depends on ByteLab GPUI must repeat both patches in its own root manifest;
dependency manifests cannot supply them. No absolute developer paths are needed.
The root patches must resolve even for a macOS or headless build that does not
activate the backends.

The compatibility packages retain the published package names and version
0.1.17 so consumers share one set of published GPUI types. The WGPU compatibility
manifest pins registry `wgpu = 30.0.1` and enables `fast-wgpu-30` by default to
select that API in the shared sources. Keep that feature enabled. Building the
fork's own root workspace instead uses its existing Git WGPU revision and is a
separate integration path. Registry 30.0.1 lacks the Vulkan surface-drop and
WebGL resize fixes noted in the fork's root Cargo.toml; renderer reuse does not
supply those fixes.

## Reproducibility limits

`Cargo.lock` records registry versions and checksums, but does not pin or hash
local path source contents. A clean ByteLab or Manager checkout alone cannot
build this configuration, and Cargo does not fetch orange-gpui automatically.
Even with all three repositories present, lockfiles alone cannot reconstruct
the matching fork changes. At this development stage some changes are
uncommitted; record the final committed revisions of all participating
repositories together before distributing a build. Do not advertise the
current local setup as reproducible from a clean public checkout. A published
release or reachable committed dependency source is needed to remove that
limitation; no unpublished Git pin is substituted here.

## Check dependency selection

From each of `ByteLab/gpui`, `ByteLab/vault`, and `ByteLabManager`, run:

```sh
cargo tree --workspace --locked --offline --target x86_64-unknown-linux-gnu \
  -i gpui-fast-linux -i gpui-fast-wgpu -i wgpu --prefix none --depth 1
```

Expect one active `gpui-fast-linux 0.1.17` from `compat/orange-linux`, one
`gpui-fast-wgpu 0.1.17` from `compat/orange-wgpu`, and registry `wgpu 30.0.1`.
`--workspace` includes the Vault GUI demo, which is not a default member.
`--offline` requires an already populated Cargo cache; omit it for an initial
dependency download. Repeating with `--target aarch64-apple-darwin` should show
no active Linux/WGPU dependencies. These are dependency-resolution checks,
not cross-compilation or desktop interaction tests.

## Focused renderer tests

The standalone WGPU compatibility package has its own committed lockfile and
dev dependencies for published GPUI bench support, image fixtures, and Naga 30
WGSL validation. Those dev dependencies do not enter consumer dependency graphs.
From the fork checkout, the GPU implementation checks can target it directly:

```sh
cargo +stable test --locked --manifest-path compat/orange-wgpu/Cargo.toml \
  --lib fast::pipelines::tests
```

The initial run may download registry packages. Its lockfile uses registry
WGPU 30.0.1 and Naga 30.0.2; it does not use the fork root's Git dependencies.
GPU rendering tests additionally need a working driver and must be reported
separately from CPU-only cache-key and shader-validation checks.
