# libopus 1.6.1 under the 0.3.3 binding

Source of the binding: crates.io `libopus_sys` 0.3.3, upstream git `d3337b16aa4f6eb8050d2cde814341f3a1809777` (<https://github.com/cijiugechu/libopus_sys>; its VCS metadata records a dirty tree, so the registry archive is authoritative). Original crate archive SHA-256: `b81c32f233fb2507347a93f97b9919493be9db7ec2249ce2c3ed0c89ad8edf60`.

`build.rs`, `Cargo.toml`, `src/`, `examples/`, `README.md`, `CHANGELOG.md`, `LICENSE` and `LICENSE-old` are copied unchanged. The only change is the codec source the binding builds: `opus/` holds the libopus **1.6.1** release tree (<https://opus-codec.org/>, `package_version` reads `1.6.1`) instead of the unversioned snapshot the crate bundles (a 1.5-series tree: its headers declare DRED and none of the 1.6 controls). `opus2` 0.4.0 requires `libopus_sys ^0.3.2`, and the snapshot in `libopus_sys` 0.4.0 likewise lacks the 1.6 controls, so no registry release links 1.6.1.

The release tree was checked against the official libopus 1.6.1 archive published by Xiph (<https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.6.1.tar.gz>, 10,472,813 bytes, SHA-256 `6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1`). All 429 vendored files match the extracted archive byte for byte; nothing in the tree is edited. `opus/COPYING` has the same SHA-256 (`01e1167d54a096d123cf6dfbbeb19587278845c6481d2d66d545669846079551`) as the copy already kept in `assets/licenses/voice`.

Files left out of `opus/`, none of which the CMake build of the default configuration reads:

- `dnn/*_data.c` (`bbwenet`, `dred_rdovae_dec`, `dred_rdovae_enc`, `dred_rdovae_stats`, `fargan`, `lace`, `lossgen`, `nolace`, `pitchdnn`, `plc`): about 23 MB of neural-network weights for DRED, OSCE, deep PLC and bandwidth extension. Those options stay off, as in the binding's build; enabling one needs these files back. Their `*_data.h` declarations stay in the tree. `dnn/dump_data.c` is also omitted.
- `doc/`, `tests/`, `m4/`.
- Autotools output: `configure`, `Makefile.in`, `aclocal.m4`, `config.guess`, `config.sub`, `config.h.in`, `compile`, `depcomp`, `install-sh`, `ltmain.sh`, `missing`, `test-driver`.

Nothing in the remaining tree is edited. The binding's generated declarations in `src/lib.rs` predate 1.6 and are unchanged; every function Serein reaches through `opus2` keeps its 1.6.1 signature, and the 1.6 additions (for example the extended-quality controls) are not declared or used. The crate's own lockfile and registry marker are omitted; the workspace lockfile controls resolution.

Remove this patch when an `opus2`-compatible `libopus_sys` release bundles libopus 1.6.1 or later.

Validation: the byte-for-byte comparison above, plus `cargo test -p discord-voice --lib`, which checks the linked version string and encodes and decodes through the library in the microphone, mixer, stream and loopback transport tests. This is not evidence of interoperability with Discord.
