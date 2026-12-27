use super::*;
const INPUT_OVERFLOW: u32 = 2;

fn wave(tag: u32, channels: u16, bits: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: tag as u16,
        nChannels: channels,
        nBlockAlign: channels * (bits / 8),
        wBitsPerSample: bits,
        ..Default::default()
    }
}

#[test]
fn float_packets_keep_the_first_one_or_two_channels_in_order() {
    for channels in [1, 2, 3, 6, 8] {
        let kept = channels.min(2);
        let format =
            PacketFormat::new(wave(WAVE_FORMAT_IEEE_FLOAT, channels, 32), None, kept).unwrap();
        let samples: Vec<_> = (0..channels * 3)
            .map(|sample| f32::from(sample) / 32.0 - 0.5)
            .collect();
        let bytes: Vec<_> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        let expected: Vec<_> = samples
            .chunks_exact(usize::from(channels))
            .flat_map(|frame| &frame[..usize::from(kept)])
            .copied()
            .collect();
        let mut output = Vec::new();
        format.decode(Some(&bytes), 3, &mut output);
        assert_eq!(output, expected, "{channels} input channels");
    }
}

#[test]
fn extensible_pcm_decodes_unsigned_and_signed_containers() {
    let cases: [(u16, &[u8]); 4] = [
        (8, &[0x00, 0xc0]),
        (16, &[0, 0x80, 0, 0x40]),
        (24, &[0, 0, 0x80, 0, 0, 0x40]),
        (32, &[0, 0, 0, 0x80, 0, 0, 0, 0x40]),
    ];
    for (bits, bytes) in cases {
        let format = PacketFormat::new(
            wave(WAVE_FORMAT_EXTENSIBLE, 2, bits),
            Some(KSDATAFORMAT_SUBTYPE_PCM),
            2,
        )
        .unwrap();
        let mut output = Vec::new();
        format.decode(Some(bytes), 1, &mut output);
        assert_eq!(output, [-1.0, 0.5], "{bits}-bit PCM");
    }
}

#[test]
fn extensible_float64_downselects_before_copying_to_callback_pcm() {
    let format = PacketFormat::new(
        wave(WAVE_FORMAT_EXTENSIBLE, 3, 64),
        Some(KSDATAFORMAT_SUBTYPE_IEEE_FLOAT),
        2,
    )
    .unwrap();
    let bytes: Vec<_> = [0.5_f64, -0.25, 0.99]
        .into_iter()
        .flat_map(f64::to_le_bytes)
        .collect();
    let mut output = Vec::new();
    format.decode(Some(&bytes), 1, &mut output);
    assert_eq!(output, [0.5, -0.25]);
}

#[test]
fn unsupported_wave_formats_are_rejected() {
    for (header, subtype) in [
        (wave(WAVE_FORMAT_PCM, 2, 12), None),
        (wave(WAVE_FORMAT_EXTENSIBLE, 2, 32), None),
        (wave(WAVE_FORMAT_IEEE_FLOAT, 1, 32), None),
    ] {
        let Err(error) = PacketFormat::new(header, subtype, 2) else {
            panic!("invalid format accepted");
        };
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}

#[test]
fn silent_packet_uses_zeros_even_with_timestamp_error() {
    let format = PacketFormat::new(wave(WAVE_FORMAT_IEEE_FLOAT, 6, 32), None, 2).unwrap();
    let silent = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;
    let discontinuity = AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32;
    let timestamp = AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32;
    let flags = PacketFlags(silent | discontinuity | timestamp);
    assert!(flags.silent());
    assert!(!PacketFlags(discontinuity).silent());
    let mut output = vec![0.5; 12];
    format.decode(None, 3, &mut output);
    assert_eq!(output, [0.0; 6]);
}

#[test]
fn arbitrary_packets_are_delivered_as_full_blocks_and_the_tail_is_delivered_once() {
    let mut blocks = CallbackBuffer::new(2);
    let frames: [usize; 8] = [1, 511, 2049, 17, 1024, 4097, 63, 256];
    let input: Vec<_> = (0..(2 * frames.iter().sum::<usize>()))
        .map(|sample| sample as f32)
        .collect();
    let mut cursor = 0;
    let mut delivered = Vec::new();
    for packet in frames {
        let end = cursor + packet * 2;
        blocks
            .push(&input[cursor..end], 0, |event| {
                let InputEvent::Pcm {
                    frames,
                    channels,
                    interleaved,
                    flags,
                } = event
                else {
                    panic!("expected PCM");
                };
                assert_eq!((frames, channels, flags), (CALLBACK_FRAMES, 2, 0));
                delivered.extend_from_slice(interleaved);
                Ok(CallbackControl::Continue)
            })
            .unwrap();
        cursor = end;
    }

    let block_samples = 2 * CALLBACK_FRAMES;
    let expected_samples = input.len() / block_samples * block_samples;
    assert_eq!(delivered, input[..expected_samples]);
    assert_eq!(blocks.samples, input[expected_samples..]);
    blocks
        .flush(|event| {
            let InputEvent::Pcm {
                frames,
                flags,
                interleaved,
                ..
            } = event
            else {
                panic!()
            };
            assert_eq!(flags, lc_capture::INPUT_TAIL);
            assert_eq!(frames * 2, input.len() - expected_samples);
            delivered.extend_from_slice(interleaved);
            Ok(CallbackControl::Continue)
        })
        .unwrap();
    blocks.flush(|_| panic!("duplicate tail")).unwrap();
    assert_eq!(delivered, input);
    blocks
        .push(&vec![0.5; block_samples], 0, |event| {
            let InputEvent::Pcm { interleaved, .. } = event else {
                panic!("expected PCM");
            };
            assert!(interleaved.iter().all(|&sample| sample == 0.5));
            Ok(CallbackControl::Continue)
        })
        .unwrap();
}

#[test]
fn discontinuity_in_partial_block_is_delivered_once() {
    let mut blocks = CallbackBuffer::new(1);
    blocks
        .push(&[1.0; 50], INPUT_OVERFLOW, |_| {
            panic!("partial block was dispatched")
        })
        .unwrap();
    let mut delivered_flags = Vec::new();
    blocks
        .push(&[0.0; 2 * CALLBACK_FRAMES], 0, |event| {
            let InputEvent::Pcm { flags, .. } = event else {
                panic!("expected PCM");
            };
            delivered_flags.push(flags);
            Ok(CallbackControl::Continue)
        })
        .unwrap();
    assert_eq!(delivered_flags, [INPUT_OVERFLOW, 0]);
}

#[test]
fn callback_stop_ends_delivery_within_the_same_packet() {
    let mut blocks = CallbackBuffer::new(1);
    let mut calls = 0;
    let control = blocks
        .push(&[0.0; 3 * CALLBACK_FRAMES], 0, |_| {
            calls += 1;
            Ok(CallbackControl::Stop)
        })
        .unwrap();
    assert_eq!(control, CallbackControl::Stop);
    assert_eq!(calls, 1);
    assert!(blocks.samples.is_empty());
}

#[test]
fn classify_packets_before_batching_and_only_trust_adjacent_positions() {
    use ContinuityEvent::*;
    let mut tracker = PacketTracker::default();
    let mut observe = |flags, frames, position, qpc_100ns| {
        tracker.observe(
            PacketInfo {
                flags: PacketFlags(flags),
                frames,
                position,
                qpc_100ns,
            },
            48000,
        )
    };
    let d = AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32;
    let s = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;
    let t = AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32;
    let gap = |frames| {
        Some(Anomaly {
            missing_frames: frames,
            timestamp_error: false,
        })
    };
    let time = Some(Anomaly {
        missing_frames: None,
        timestamp_error: true,
    });
    assert_eq!(observe(d, 0, 10, 10), None);
    assert_eq!(observe(s | d, 480, 0, 100), Some(StartDiscontinuity));
    assert_eq!(observe(d, 480, 480, 100100), gap(None));
    assert_eq!(observe(d, 480, 1200, 250100), gap(Some(240)));
    assert_eq!(observe(s, 480, 1680, 350100), None);
    assert_eq!(observe(0, 480, 2208, 460100), gap(Some(48)));
    assert_eq!(observe(d | t, 480, 3000, 550100), time);
    assert_eq!(observe(d, 480, 5000, 750100), gap(None));
    assert_eq!(observe(0, 480, 5480, 20), time);
    assert_eq!(observe(0, 480, 9000, 750100), None);
    assert_eq!(observe(0, 480, 7800, 850100), time);
    assert_eq!(observe(0, 480, 9960, 950100), None);
    assert_eq!(observe(d, 480, 5000000, 1050100), time);
    assert_eq!(observe(d, 480, u64::MAX, 1150100), time);
    let mut first = PacketTracker::default();
    assert_eq!(
        first.observe(
            PacketInfo {
                flags: PacketFlags(t | d),
                frames: 2,
                position: 0,
                qpc_100ns: 3
            },
            16000
        ),
        time
    );
    assert_eq!(
        first.observe(
            PacketInfo {
                flags: PacketFlags(d),
                frames: 2,
                position: 2,
                qpc_100ns: 4
            },
            16000
        ),
        gap(None)
    );
    let mut clean = PacketTracker::default();
    assert_eq!(
        clean.observe(
            PacketInfo {
                flags: PacketFlags(0),
                frames: 2,
                position: 0,
                qpc_100ns: 3
            },
            16000
        ),
        None
    );
    assert_eq!(
        clean.observe(
            PacketInfo {
                flags: PacketFlags(d),
                frames: 2,
                position: 2,
                qpc_100ns: 4
            },
            16000
        ),
        gap(None)
    );
}
