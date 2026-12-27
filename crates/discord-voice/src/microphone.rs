//! Microphone Opus settings, packetization and peak limiting.
use crate::limiter::{Limiter, Ramp};
use crate::{CaptureFrame, MAX_OPUS_PACKET, StereoFrame};
use model::voice_settings::{AudioPanel, FrameSize, LIMITER_CEILING_DB, MicrophoneQuality};
use opus2::{Application, Bitrate, Channels, Encoder, Signal};

/// Loss Opus plans for when in-band FEC is on; low enough to keep speech quality.
const EXPECTED_LOSS_PERCENT: i32 = 10;
/// One 20 ms stereo capture frame, interleaved: 960 sample-frames.
const FRAME_SAMPLES: usize = 1_920;
/// Samples per channel in one 20 ms capture frame.
const FRAME_RATE_SAMPLES: u32 = 960;
/// Largest frame grouping the Audio Panel offers.
const MAX_FRAMES: usize = FrameSize::Ms60.frames();
/// 8D phase advance for one 20 ms capture frame, independent of the packet grouping.
const ROTATION_TICK_SECONDS: f32 = 0.020;

fn limiter_ceiling() -> f32 {
	10f32.powf(LIMITER_CEILING_DB / 20.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Encoding {
	quality: MicrophoneQuality,
	bitrate: u32,
	/// The capture carries two distinct channels.
	stereo: bool,
	/// Opus complexity 0..=10, from the audio panel.
	complexity: u8,
	/// Send one channel regardless of capture or quality, from the audio panel.
	mono: bool,
}
impl Encoding {
	pub(crate) fn new(
		quality: MicrophoneQuality,
		channel_bitrate: Option<u32>,
		stereo: bool,
	) -> Self {
		Self {
			quality,
			bitrate: quality.bitrate(channel_bitrate),
			stereo,
			complexity: 10,
			mono: false,
		}
	}

	/// Fold in Buu's Audio Panel: the panel bitrate caps the encoder, and its complexity and
	/// mono switch override the defaults. The boost is applied to the samples by `Packetizer`.
	pub(crate) fn panel(mut self, panel: AudioPanel) -> Self {
		let panel = panel.sanitized();
		self.bitrate = self.bitrate.min(panel.bitrate);
		self.complexity = panel.complexity;
		self.mono = panel.mono;
		self
	}

	/// Configure an encoder created for stereo 48 kHz. Opus accepts these between frames, so a
	/// call can switch without a new encoder.
	pub(crate) fn apply(self, encoder: &mut Encoder) -> Result<(), &'static str> {
		let maximum = self.quality == MicrophoneQuality::Maximum;
		// Within 8_000..=510_000, so the cast is exact.
		encoder
			.set_bitrate(Bitrate::Bits(self.bitrate as i32))
			.map_err(|_| "Opus bitrate configuration failed")?;
		// Maximum keeps upstream's constant 1,275-byte packets; the channel mode varies the
		// rate with the signal, as Discord's client does, and stays near the target.
		encoder
			.set_vbr(!maximum)
			.map_err(|_| "Opus VBR configuration failed")?;
		encoder
			.set_vbr_constraint(!maximum)
			.map_err(|_| "Opus VBR constraint configuration failed")?;
		encoder
			.set_signal(if maximum { Signal::Music } else { Signal::Auto })
			.map_err(|_| "Opus signal configuration failed")?;
		// Mono capture as stereo only pays off at the maximum rate. A stereo capture leaves the
		// choice to Opus, which keeps both channels unless the bitrate is too low for them.
		encoder
			.set_force_channels(if self.mono {
				Some(Channels::Mono)
			} else if maximum {
				Some(Channels::Stereo)
			} else if self.stereo {
				None
			} else {
				Some(Channels::Mono)
			})
			.map_err(|_| "Opus channel configuration failed")?;
		encoder
			.set_inband_fec(!maximum)
			.map_err(|_| "Opus FEC configuration failed")?;
		encoder
			.set_packet_loss_perc(if maximum { 0 } else { EXPECTED_LOSS_PERCENT })
			.map_err(|_| "Opus packet-loss configuration failed")?;
		encoder
			.set_complexity(i32::from(self.complexity.min(10)))
			.map_err(|_| "Opus complexity configuration failed")?;
		Ok(())
	}
}

/// One Opus packet ready for DAVE and RTP transport.
pub(crate) struct Packet {
	pub bytes: Vec<u8>,
	/// Samples per channel carried by the packet (960, 1920 or 2880).
	pub samples: u32,
}

/// Owns the microphone encoder and groups 20 ms capture frames into the panel's 20/40/60 ms
/// packets. The boost, placement and limiter run per 20 ms frame before grouping, so the
/// limiter's lookahead and the 8D rotation do not depend on the packet size.
pub(crate) struct Packetizer {
	encoder: Encoder,
	encoding: Encoding,
	target: FrameSize,
	pending: Box<[f32]>,
	pending_frames: usize,
	limiter: Limiter,
	pan_phase: f32,
}
impl Packetizer {
	pub(crate) fn new(
		quality: MicrophoneQuality,
		channel_bitrate: Option<u32>,
		panel: AudioPanel,
	) -> Result<Self, &'static str> {
		let mut encoder = Encoder::new(48_000, Channels::Stereo, Application::Audio)
			.map_err(|_| "Opus encoder initialization failed")?;
		let encoding = Encoding::new(quality, channel_bitrate, false).panel(panel);
		encoding.apply(&mut encoder)?;
		// Capture is 32-bit float; the source carries at least 24 significant bits.
		encoder
			.set_lsb_depth(24)
			.map_err(|_| "Opus LSB depth configuration failed")?;
		encoder
			.set_max_bandwidth(opus2::Bandwidth::Fullband)
			.map_err(|_| "Opus bandwidth configuration failed")?;
		encoder
			.set_dtx(false)
			.map_err(|_| "Opus DTX configuration failed")?;
		Ok(Self {
			encoder,
			encoding,
			target: panel.sanitized().frame,
			pending: vec![0.0; MAX_FRAMES * FRAME_SAMPLES].into_boxed_slice(),
			pending_frames: 0,
			limiter: Limiter::with_ceiling(limiter_ceiling()),
			pan_phase: 0.0,
		})
	}

	/// Processes one 20 ms capture frame and returns any completed packets. A packet-size change
	/// flushes the pending group as its own shorter packet before the new size applies.
	pub(crate) fn push(
		&mut self,
		frame: CaptureFrame,
		quality: MicrophoneQuality,
		channel_bitrate: Option<u32>,
		panel: AudioPanel,
	) -> Result<Vec<Packet>, &'static str> {
		let panel = panel.sanitized();
		let mut out = Vec::new();
		let requested = panel.frame;
		if requested != self.target {
			if self.pending_frames != 0 {
				out.push(self.take_packet()?);
			}
			self.target = requested;
		}
		let wanted = Encoding::new(quality, channel_bitrate, frame.stereo).panel(panel);
		if wanted != self.encoding {
			wanted.apply(&mut self.encoder)?;
			self.encoding = wanted;
		}
		let start = self.pending_frames * FRAME_SAMPLES;
		self.pending[start..start + FRAME_SAMPLES].copy_from_slice(&processed_frame(
			&frame,
			panel,
			&mut self.pan_phase,
			&mut self.limiter,
		));
		self.pending_frames += 1;
		if self.pending_frames == self.target.frames() {
			out.push(self.take_packet()?);
		}
		Ok(out)
	}

	/// Emits a pending partial group when speech stops or the packet size changes.
	pub(crate) fn flush(&mut self) -> Result<Option<Packet>, &'static str> {
		if self.pending_frames == 0 {
			Ok(None)
		} else {
			self.take_packet().map(Some)
		}
	}

	fn take_packet(&mut self) -> Result<Packet, &'static str> {
		let frames = self.pending_frames;
		debug_assert!((1..=MAX_FRAMES).contains(&frames));
		let samples = (frames as u32) * FRAME_RATE_SAMPLES;
		let interleaved = samples as usize * 2;
		let mut encoded = [0u8; MAX_OPUS_PACKET];
		let length = self
			.encoder
			.encode_float(&self.pending[..interleaved], &mut encoded)
			.map_err(|_| "Opus encoding failed")?;
		self.pending_frames = 0;
		Ok(Packet {
			bytes: encoded[..length].to_vec(),
			samples,
		})
	}

	/// Drops pending audio and resets the limiter after a stall, mute or security change.
	pub(crate) fn clear(&mut self) {
		self.pending_frames = 0;
		self.limiter.reset();
	}
}

/// Applies the Audio Panel boost, placement and mono switch to one 20 ms frame without limiting.
fn apply_panel(frame: &CaptureFrame, panel: AudioPanel, pan_phase: &mut f32) -> StereoFrame {
	let gain = panel.mic_gain();
	let mut stereo = [0.0f32; FRAME_SAMPLES];
	for (sample, out) in frame.samples.iter().zip(&mut stereo) {
		*out = if sample.is_finite() {
			sample * gain
		} else {
			0.0
		};
	}
	if panel.panning() {
		let position = if panel.spatial_8d {
			let step =
				std::f32::consts::TAU / panel.rotate_seconds().max(0.1) * ROTATION_TICK_SECONDS;
			*pan_phase = (*pan_phase + step).rem_euclid(std::f32::consts::TAU);
			let height = panel.pan_position()[1];
			[pan_phase.sin(), height, pan_phase.cos()]
		} else {
			panel.pan_position()
		};
		let [left, right] = AudioPanel::spatial_gains(position);
		for pair in stereo.as_chunks_mut::<2>().0 {
			let mono = (pair[0] + pair[1]) * 0.5;
			pair[0] = mono * left;
			pair[1] = mono * right;
		}
	}
	if panel.mono {
		fold_mono(&mut stereo);
	}
	stereo
}

/// Applies the Audio Panel boost and placement to one 20 ms frame, then bounds it with the
/// lookahead limiter. The limiter runs per frame so its one-block delay is independent of how
/// many frames are grouped into an Opus packet.
fn processed_frame(
	frame: &CaptureFrame,
	panel: AudioPanel,
	pan_phase: &mut f32,
	limiter: &mut Limiter,
) -> [f32; FRAME_SAMPLES] {
	let mut stereo = apply_panel(frame, panel, pan_phase);
	limiter.apply(&mut stereo, 2);
	stereo
}

fn fold_mono(stereo: &mut StereoFrame) {
	for pair in stereo.as_chunks_mut::<2>().0 {
		let mono = (pair[0] + pair[1]) * 0.5;
		pair[0] = mono;
		pair[1] = mono;
	}
}

/// Local microphone preview: the Audio Panel boost, placement, mono switch and limiter run on
/// each 20 ms frame, then the speaker volume is ramped and bounded by the same ceiling.
pub(crate) struct PreviewProcessor {
	gain: Ramp,
	limiter: Limiter,
	pan_phase: f32,
}
impl PreviewProcessor {
	pub(crate) fn new() -> Self {
		Self {
			gain: Ramp::default(),
			limiter: Limiter::with_ceiling(limiter_ceiling()),
			pan_phase: 0.0,
		}
	}
	pub(crate) fn reset(&mut self) {
		self.gain.reset();
		self.limiter.reset();
		self.pan_phase = 0.0;
	}
	pub(crate) fn process(
		&mut self,
		frame: &CaptureFrame,
		panel: AudioPanel,
		output_gain: f32,
	) -> StereoFrame {
		let panel = panel.sanitized();
		let mut heard = apply_panel(frame, panel, &mut self.pan_phase);
		self.gain.apply(&mut heard, output_gain);
		self.limiter.apply(&mut heard, 2);
		heard
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use opus2::{Application, Decoder};

	fn encoder() -> Encoder {
		Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap()
	}

	fn capture(sample: f32) -> CaptureFrame {
		CaptureFrame {
			samples: [sample; FRAME_SAMPLES],
			stereo: false,
		}
	}

	/// Encodes 20 frames of a steady tone and returns the last 10 packets, after rate control
	/// has settled.
	fn packets(encoder: &mut Encoder) -> Vec<Vec<u8>> {
		let input = std::array::from_fn::<_, 1920, _>(|i| ((i / 2) as f32 * 0.06).sin() * 0.2);
		let mut encoded = [0; 1275];
		(0..20)
			.map(|_| {
				let length = encoder.encode_float(&input, &mut encoded).unwrap();
				encoded[..length].to_vec()
			})
			.skip(10)
			.collect()
	}

	fn packet(encoding: Encoding) -> Vec<u8> {
		let mut encoder = encoder();
		encoding.apply(&mut encoder).unwrap();
		packets(&mut encoder).pop().unwrap()
	}

	fn average(packets: &[Vec<u8>]) -> usize {
		packets.iter().map(Vec::len).sum::<usize>() / packets.len()
	}

	#[test]
	fn channel_mode_sends_mono_near_the_channel_rate_and_maximum_keeps_stereo_cbr() {
		let channel = packet(Encoding::new(
			MicrophoneQuality::Channel,
			Some(64_000),
			false,
		));
		assert_eq!(
			opus2::packet::get_nb_channels(&channel).unwrap(),
			Channels::Mono
		);
		// 64 kb/s is 160 bytes per 20 ms frame; constrained VBR stays well below the maximum.
		assert!(channel.len() < 400, "{} bytes", channel.len());
		let maximum = packet(Encoding::new(
			MicrophoneQuality::Maximum,
			Some(64_000),
			false,
		));
		assert_eq!(
			opus2::packet::get_nb_channels(&maximum).unwrap(),
			Channels::Stereo
		);
		assert_eq!(maximum.len(), 1275);
		// A stereo capture keeps both channels at the channel's own bitrate.
		let stereo = packet(Encoding::new(
			MicrophoneQuality::Channel,
			Some(64_000),
			true,
		));
		assert_eq!(
			opus2::packet::get_nb_channels(&stereo).unwrap(),
			Channels::Stereo
		);
		assert!(stereo.len() < 400, "{} bytes", stereo.len());
		// Peers decode either form with the same stereo or mono decoder.
		let mut decoder = Decoder::new(48_000, Channels::Mono).unwrap();
		let mut out = [0.0; 960];
		for packet in [channel, maximum, stereo] {
			assert_eq!(decoder.decode_float(&packet, &mut out, false).unwrap(), 960);
		}
	}

	/// A call keeps one encoder, so quality and channel-bitrate changes must apply in place.
	#[test]
	fn one_encoder_switches_modes_and_bitrates_during_a_call() {
		let mut encoder = encoder();
		let mut decoder = Decoder::new(48_000, Channels::Stereo).unwrap();
		let mut out = [0.0; 1920];
		let mut step = |encoding: Encoding| {
			encoding.apply(&mut encoder).unwrap();
			let packets = packets(&mut encoder);
			for packet in &packets {
				assert_eq!(decoder.decode_float(packet, &mut out, false).unwrap(), 960);
			}
			packets
		};
		let low = step(Encoding::new(
			MicrophoneQuality::Channel,
			Some(32_000),
			false,
		));
		let high = step(Encoding::new(
			MicrophoneQuality::Channel,
			Some(128_000),
			false,
		));
		let maximum = step(Encoding::new(
			MicrophoneQuality::Maximum,
			Some(128_000),
			false,
		));
		let back = step(Encoding::new(
			MicrophoneQuality::Channel,
			Some(64_000),
			false,
		));

		for packet in low.iter().chain(&high).chain(&back) {
			assert_eq!(
				opus2::packet::get_nb_channels(packet).unwrap(),
				Channels::Mono
			);
		}
		// 32 and 128 kb/s are 80 and 320 bytes per 20 ms frame.
		assert!(
			average(&high) > 2 * average(&low),
			"{} vs {} bytes",
			average(&high),
			average(&low)
		);
		for packet in &maximum {
			assert_eq!(
				opus2::packet::get_nb_channels(packet).unwrap(),
				Channels::Stereo
			);
			assert_eq!(packet.len(), 1275);
		}
		assert!(average(&back) < 400, "{} bytes", average(&back));
	}

	/// Dropping the `libopus_sys` patch would silently link the binding's older bundled codec.
	#[test]
	fn the_vendored_libopus_release_is_linked() {
		assert!(opus2::version().contains("1.6.1"), "{}", opus2::version());
	}

	#[test]
	fn a_known_channel_bitrate_changes_the_encoding() {
		assert_ne!(
			Encoding::new(MicrophoneQuality::Channel, None, false),
			Encoding::new(MicrophoneQuality::Channel, Some(96_000), false)
		);
		assert_eq!(
			Encoding::new(MicrophoneQuality::Maximum, None, false),
			Encoding::new(MicrophoneQuality::Maximum, Some(96_000), false)
		);
	}

	#[test]
	fn packetizer_groups_frames_and_flushes_partial_packets() {
		for (size, frames, samples) in [
			(FrameSize::Ms20, 1usize, 960u32),
			(FrameSize::Ms40, 2, 1920),
			(FrameSize::Ms60, 3, 2880),
		] {
			let panel = AudioPanel {
				frame: size,
				..Default::default()
			};
			let mut packetizer =
				Packetizer::new(MicrophoneQuality::Channel, Some(64_000), panel).unwrap();
			let mut emitted = Vec::new();
			for _ in 0..frames {
				emitted.extend(
					packetizer
						.push(
							capture(0.1),
							MicrophoneQuality::Channel,
							Some(64_000),
							panel,
						)
						.unwrap(),
				);
			}
			assert_eq!(emitted.len(), 1);
			assert_eq!(emitted[0].samples, samples);
			let mut decoder = Decoder::new(48_000, Channels::Stereo).unwrap();
			let mut pcm = [0.0; 5760];
			assert_eq!(
				decoder
					.decode_float(&emitted[0].bytes, &mut pcm, false)
					.unwrap() as u32,
				samples
			);
			if frames > 1 {
				assert!(
					packetizer
						.push(
							capture(0.1),
							MicrophoneQuality::Channel,
							Some(64_000),
							panel
						)
						.unwrap()
						.is_empty()
				);
				let flushed = packetizer.flush().unwrap().expect("partial group flushes");
				assert_eq!(flushed.samples, 960);
			}
		}
	}

	#[test]
	fn maximum_quality_sixty_ms_packet_fits_the_transport_budget() {
		let panel = AudioPanel {
			frame: FrameSize::Ms60,
			..Default::default()
		};
		let mut packetizer =
			Packetizer::new(MicrophoneQuality::Maximum, Some(64_000), panel).unwrap();
		let mut emitted = Vec::new();
		for _ in 0..3 {
			emitted.extend(
				packetizer
					.push(
						capture(0.2),
						MicrophoneQuality::Maximum,
						Some(64_000),
						panel,
					)
					.unwrap(),
			);
		}
		assert_eq!(emitted.len(), 1);
		assert_eq!(emitted[0].samples, 2880);
		assert_eq!(emitted[0].bytes.len(), MAX_OPUS_PACKET);
		assert_eq!(
			opus2::packet::get_nb_channels(&emitted[0].bytes).unwrap(),
			Channels::Stereo
		);
	}

	#[test]
	fn shrinking_packet_size_flushes_pending_frames_before_new_grouping() {
		let panel60 = AudioPanel {
			frame: FrameSize::Ms60,
			..Default::default()
		};
		let panel20 = AudioPanel {
			frame: FrameSize::Ms20,
			..Default::default()
		};
		let mut packetizer =
			Packetizer::new(MicrophoneQuality::Channel, Some(64_000), panel60).unwrap();
		assert!(
			packetizer
				.push(
					capture(0.1),
					MicrophoneQuality::Channel,
					Some(64_000),
					panel60
				)
				.unwrap()
				.is_empty()
		);
		assert!(
			packetizer
				.push(
					capture(0.1),
					MicrophoneQuality::Channel,
					Some(64_000),
					panel60
				)
				.unwrap()
				.is_empty()
		);
		let packets = packetizer
			.push(
				capture(0.1),
				MicrophoneQuality::Channel,
				Some(64_000),
				panel20,
			)
			.unwrap();
		assert_eq!(packets.len(), 2);
		assert_eq!((packets[0].samples, packets[1].samples), (1920, 960));
	}

	#[test]
	fn boost_is_bounded_by_the_microphone_limiter() {
		let panel = AudioPanel {
			mic_gain_centidb: model::voice_settings::MAX_MIC_GAIN_CENTIDB,
			..Default::default()
		};
		let mut phase = 0.0;
		let mut limiter = Limiter::with_ceiling(limiter_ceiling());
		let source = CaptureFrame {
			samples: std::array::from_fn(|index| ((index / 2) as f32 * 0.05).sin() * 0.02),
			stereo: true,
		};
		let processed = processed_frame(&source, panel, &mut phase, &mut limiter);
		let ceiling = limiter_ceiling();
		assert!(
			processed
				.iter()
				.all(|sample| sample.is_finite() && sample.abs() <= ceiling + 1e-5)
		);
		assert!(
			processed.iter().any(|sample| sample.abs() > ceiling * 0.8),
			"the limiter must still pass audible signal"
		);
	}

	#[test]
	fn eight_d_rotation_uses_the_capture_tick_not_the_packet_size() {
		let base = AudioPanel {
			spatial_8d: true,
			rotate_decisec: 40,
			..Default::default()
		};
		let mut first = 0.0;
		let mut second = 0.0;
		let mut limiter = Limiter::with_ceiling(limiter_ceiling());
		let _ = processed_frame(
			&capture(0.1),
			AudioPanel {
				frame: FrameSize::Ms20,
				..base
			},
			&mut first,
			&mut limiter,
		);
		let _ = processed_frame(
			&capture(0.1),
			AudioPanel {
				frame: FrameSize::Ms60,
				..base
			},
			&mut second,
			&mut limiter,
		);
		assert!(first > 0.0);
		assert!((first - second).abs() < 1e-6);
	}

	#[test]
	fn preview_processor_reflects_panel_boost_placement_mono_and_output_gain() {
		let ceiling = limiter_ceiling();
		let frame = CaptureFrame {
			samples: [0.25; 1920],
			stereo: true,
		};
		let mut preview = PreviewProcessor::new();
		let loud = AudioPanel {
			mic_gain_centidb: model::voice_settings::MAX_MIC_GAIN_CENTIDB,
			mono: true,
			..Default::default()
		};
		let heard = preview.process(&frame, loud, 2.0);
		assert!(
			heard
				.iter()
				.all(|sample| sample.is_finite() && sample.abs() <= ceiling + 1e-5)
		);
		for pair in heard.as_chunks::<2>().0 {
			assert_eq!(pair[0], pair[1], "mono preview must fold both channels");
		}
		let mut panned = PreviewProcessor::new();
		let panel = AudioPanel {
			pan_x_centi: 100,
			..Default::default()
		};
		let heard = panned.process(
			&CaptureFrame {
				samples: [0.25; 1920],
				stereo: false,
			},
			panel,
			1.0,
		);
		// The limiter delays one 1 ms block; compare the output after that delay.
		let delayed = &heard[crate::limiter::BLOCK * 2..];
		assert!(
			delayed[1].abs() > delayed[0].abs(),
			"right pan must favour the right channel"
		);
	}

	#[test]
	fn panning_downmixes_stereo_and_mono_folds_both_channels() {
		let stereo = CaptureFrame {
			samples: std::array::from_fn(|index| if index % 2 == 0 { 0.4 } else { 0.0 }),
			stereo: true,
		};
		let mut phase = 0.0;
		let mut limiter = Limiter::with_ceiling(limiter_ceiling());
		let panned = processed_frame(
			&stereo,
			AudioPanel {
				pan_x_centi: 100,
				..Default::default()
			},
			&mut phase,
			&mut limiter,
		);
		let delayed = &panned[crate::limiter::BLOCK * 2..];
		assert!(
			delayed[1] > delayed[0] + 0.1,
			"right pan must favour the right channel"
		);
		let mut phase = 0.0;
		let mut limiter = Limiter::with_ceiling(limiter_ceiling());
		let mono = processed_frame(
			&stereo,
			AudioPanel {
				mono: true,
				..Default::default()
			},
			&mut phase,
			&mut limiter,
		);
		let delayed = &mono[crate::limiter::BLOCK * 2..];
		assert!((delayed[0] - delayed[1]).abs() < 1e-6);
		assert!(delayed[0].abs() > 0.1);
	}
}
