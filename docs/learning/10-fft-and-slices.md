# 10. Numbers in bulk: slices, iterators and the FFT

Code: `crates/unz-core/src/quality.rs`, `crates/unz-core/src/analysis/`.

## Audio is a `&[f32]`

A decoded track is one long `Vec<f32>` (mono, one number per sample). Functions that only read it
take a *slice*, `&[f32]`: a pointer plus a length, like `(const float *p, size_t n)` in C, except the
length travels with the pointer and every index is checked. `&samples[start..start + 4096]` is a
smaller slice of the same memory, with no copy (book ch. 4.3).

## Iterators instead of index loops

Applying a window to one slice, in C:

```c
for (size_t i = 0; i < N; i++) in[i] = s[start + i] * w[i];
```

In `quality.rs` (`slice_power`):

```rust
let mut input: Vec<f32> = samples[start..start + FFT_SIZE]
    .iter()
    .zip(window)            // pairs (sample, weight); stops at the shorter one
    .map(|(s, w)| s * w)
    .collect();
```

`zip` can't run past either end, so there is no bounds bug to make, and the compiler removes the
checks and often vectorizes the loop: iterator chains like this compile to the same machine code as the
C loop (book ch. 13.4). Other ones used here:

- `.iter_mut().zip(other)`: add one spectrum into a running total in place (`spectrum`).
- `.windows(3)`: every run of 3 neighbours, `[a,b,c]`, `[b,c,d]`… (smoothing in `analysis/energy.rs`).
- `.fold(f64::NEG_INFINITY, f64::max)`: the largest value. Floats have no `Ord` (NaN), so
  `.max()` isn't available on `f64`; `fold` with `f64::max` is the usual workaround.

## The FFT

An FFT turns 4096 samples (about 0.1 s) into 2049 frequency bins: how much of each frequency
there is. `realfft` is the Rust equivalent of FFTW's real-input transform:

```rust
let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE); // once: pick the algorithm
let mut output = fft.make_output_vec();                          // 2049 complex numbers
fft.process(&mut input, &mut output).expect("buffer sizes match the plan");
output.iter().map(|c| c.norm_sqr() as f64).collect()             // power per bin
```

Planning is slow, running is fast, so the plan is made once and reused for every slice. `process`
takes `&mut input` because it uses the input as scratch space: the signature tells you it will be
overwritten, which in C you'd only learn from the docs.

The *Hann window* (`hann`) fades each slice in and out. Without it the hard edges of a cut-out
slice show up as fake high frequencies, which is exactly what the fake-lossless check looks for.

## What it finds

A real lossless file has sound up to about 20-22 kHz. An MP3 encoder throws away everything above
16-20 kHz with a steep filter; converting that MP3 to FLAC keeps the cliff. `cutoff` looks for that
cliff in the averaged spectrum; the spectrogram on the track page shows it as a dark band at the top.

## Exercise

`hann` computes the window with `f64` and converts each value. Make a version that returns a
fixed-size array, `fn hann<const N: usize>() -> [f32; N]` (const generics, Rust reference
"Generic parameters"), and use it in `spectrum`. Done when `cargo test -p unz-core quality` passes.
