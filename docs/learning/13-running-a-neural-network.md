# 13. Running a neural network: ONNX, tract and tensors

Code: `crates/unz-core/src/sound/mel.rs`, `crates/unz-core/src/sound/model.rs`.

## The model is a file

A trained neural network is a list of operations (multiply by this matrix, add this, take the
maximum of that) plus the numbers they use, millions of them. **ONNX** is a file format for
exactly that, so a model trained in TensorFlow or PyTorch can run elsewhere. Think of it as a
compiled program for a very simple virtual machine whose only data type is the array.

[tract](https://github.com/sonos/tract) is such a virtual machine, written in Rust. No Python, no
C++ runtime to install, nothing to bundle for Windows: it's one more crate.

```rust
let model = tract_onnx::onnx()
    .model_for_path(path)?   // read the file: a graph of operations
    .into_optimized()?       // merge and simplify operations for this machine
    .into_runnable()?;       // fix the order to run them in
```

`into_runnable` returns an `Arc<TypedSimplePlan>`: the plan is shared (reference-counted) because
`run` takes `self: &Arc<Self>`. That's a Rust detail worth noticing: a method can say which kind
of pointer it must be called through. The compiler told us so when the field was a plain
`TypedSimplePlan`: "the method is available for `Arc<SimplePlan<…>>`".

## Tensors are arrays with a shape

The model wants a **tensor** of shape `[n, 128, 96]`: `n` patches, each 128 time steps of 96
frequency bands. In memory it's one flat `Vec<f32>` of `n·128·96` numbers; the shape says how to
read it (row-major, like a C array `float x[n][128][96]`).

```rust
let input: Tensor = tract_ndarray::Array3::from_shape_vec((k, PATCH, BANDS), chunk.to_vec())?.into();
let out = self.effnet.run(tvec!(input.into()))?;
let styles = out[0].to_plain_array_view::<f32>()?;   // [k, 400]
let embedding = out[1].to_plain_array_view::<f32>()?; // [k, 1280]
```

`n` is left open in the file ("dynamic batch"): the first try, which told tract the input was
`[4, 128, 96]`, failed with "Impossible to unify Sym(batch_size) with Val(4)". Leaving the shape
to the model and just running it with any `k` works.

## The hard part is the input, not the model

The model never hears audio. It sees a **mel spectrogram**: how loud each of 96 frequency bands
is, every 16 ms. Bands are narrow in the bass and wide in the treble, roughly the way ears
group pitches (the "mel" scale). It's the same FFT as [note 10](10-fft-and-slices.md), then each
band adds up a triangle of FFT bins.

The model learned from spectrograms made one exact way, so ours has to match that way, number
for number. Different window, scale or log, and the model still answers, just wrongly. Nothing
crashes; the results are quietly worse. So `mel.rs` copies Essentia's recipe and the doc comment
lists every choice: 16 kHz, 512-sample frames every 256, Hann window, power spectrum, Slaney mel
bands with equal-area triangles, `log10(1 + 10000·x)`, patches of 128 frames every 62.

How we know it matches: Essentia (Python) saved its intermediate arrays for one track, and a
throwaway Rust program compared each stage:

| stage | largest difference |
|---|---|
| filter bank (96 × 257 weights) | 2.9e-7 |
| mel spectrogram | 1.3e-4 |
| the model's 400 outputs | 2.8e-5 |

Then the whole pipeline (our decoding and resampling too) on the same track gave Electro 0.544,
Techno 0.345, Acid 0.154 where Essentia says 0.53, 0.33, 0.16.

Compare stage by stage, not just the end: a bug in the filter bank would also show up in the
final numbers, but you wouldn't know where it came from.

## Small things that save time

- **Sparse filter bank.** Each mel triangle covers only a few of the 257 FFT bins. `Band` keeps
  the first bin and the non-zero weights, so a frame costs ~500 multiplications instead of 24,672.
- **Fewer patches.** A 7-minute track has ~420 overlapping patches. `hear` takes at most 64,
  spread over the track; the average barely changes and it's 6× faster.
- **Load once.** Loading and optimizing the model takes a moment, so `model::shared` keeps it in a
  `static Mutex<Option<…>>` ([note 6](06-closures-and-statics.md)) and hands out `Arc` clones.

## Exercise

`hear` averages the 400 style scores over the patches. Return the *spread* too: for each style,
in how many patches it scores above 0.3. A track that's "Techno" in every patch is different from
one that's "Techno" for half and "Ambient" for the rest (a long intro). Add a `peaks: Vec<u16>` to
`Heard` and a test with a fake `Models`-free helper that takes the per-patch scores. Done when
`cargo test -p unz-core sound` passes.
