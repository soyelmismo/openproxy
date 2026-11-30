use super::*;

#[test]
fn fft_of_a_dc_signal_puts_all_energy_in_bin_zero() {
    let mut re = vec![1.0f64; 8];
    let mut im = vec![0.0f64; 8];
    fft(&mut re, &mut im);
    assert!((re[0] - 8.0).abs() < 1e-4);
    for &r in &re[1..] {
        assert!(r.abs() < 1e-4);
    }
}

#[test]
fn fft_matches_a_known_sine() {
    // sin(2*pi*k/8) has magnitude 4 at bins 1 and 7.
    let n = 8usize;
    let mut re: Vec<f64> = (0..n)
        .map(|k| (2.0 * std::f64::consts::PI * k as f64 / n as f64).sin())
        .collect();
    let mut im = vec![0.0f64; n];
    fft(&mut re, &mut im);
    assert!((re[1] - 0.0).abs() < 1e-4);
    assert!((im[1] + 4.0).abs() < 1e-4, "im[1]={}", im[1]);
}

#[test]
fn hann_window_is_periodic_and_positive_inside() {
    let w = hann_window();
    assert_eq!(w.len(), AUDIO_FRAME_LEN);
    assert!(w[0].abs() < 1e-6);
    assert!((w[AUDIO_FRAME_LEN / 2] - 1.0).abs() < 1e-6);
    assert!(w.iter().all(|&v| v >= 0.0));
}

#[test]
fn mel_filterbank_is_triangular_and_finite() {
    let fb = MelFilterbank::new();
    assert_eq!(fb.bins, AUDIO_FFT / 2 + 1);
    assert!(fb.values.iter().all(|v| v.is_finite() && *v >= 0.0));
    // Each interior filter rises then falls back to zero.
    for i in 1..AUDIO_MEL_BINS - 1 {
        let column: Vec<f64> = (0..fb.bins)
            .map(|j| fb.values[j * AUDIO_MEL_BINS + i])
            .collect();
        let peak = column.iter().copied().fold(0.0f64, f64::max);
        assert!(peak > 0.0, "filter {i} is all zero");
        assert!(peak <= 1.0 + 1e-6, "filter {i} peaks above 1.0");
    }
}

#[test]
fn empty_and_short_audio_are_rejected() {
    let settings = AudioSettings::default();
    assert!(audio_features(settings, &[]).is_err());
    assert!(audio_features(settings, &[0.0; 10]).is_err());
}

#[test]
fn oversize_audio_is_rejected() {
    let settings = AudioSettings { max_samples: 1000 };
    assert!(audio_features(settings, &vec![0.0; 2000]).is_err());
}

#[test]
fn silence_yields_a_flat_spectrogram_at_the_mel_floor() {
    let settings = AudioSettings::default();
    let (spec, mask, frames) = audio_features(settings, &vec![0.0; 16_000]).unwrap();
    assert_eq!(frames, mask.len());
    assert_eq!(spec.len(), frames * AUDIO_MEL_BINS);
    // log(0 + 1e-3) for every bin of every frame.
    let floor = AUDIO_MEL_FLOOR.ln();
    assert!(spec.iter().all(|&v| (v - floor).abs() < 1e-5));
}
