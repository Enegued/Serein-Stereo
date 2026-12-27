// SPDX-License-Identifier: MPL-2.0
// Serein modifications to hpke-rs, 2026.
// Serein security backport: use RustCrypto SHAKE256 instead of the vulnerable
// libcrux-sha3 dependency pinned by this HPKE release. Same standard XOF output.
/// Computes the SHAKE256 XOF output into a fixed-size array.
pub fn shake256<const BYTES: usize>(input: &[u8]) -> [u8; BYTES] {
	use sha3::digest::{ExtendableOutput, Update, XofReader};
	let mut hash = sha3::Shake256::default();
	hash.update(input);
	let mut output = [0; BYTES];
	hash.finalize_xof().read(&mut output);
	output
}
