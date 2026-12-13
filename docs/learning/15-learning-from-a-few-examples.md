# 15. Learning from a few examples: why the simple method won

Code: `crates/unz-core/src/sound/tags.rs`.

## The problem

You tag three tracks "Hypnotic". Which other tracks are hypnotic? Each track has an **embedding**:
1280 numbers from the sound model ([note 13](13-running-a-neural-network.md)), arranged so that
tracks that sound alike have similar numbers. So the question becomes: which tracks' numbers look
like those three?

## First try: logistic regression

The textbook answer is a classifier. Logistic regression is the simplest: a weight per number,
`score = sigmoid(w · x + b)`, with weights found by gradient descent so that tagged tracks score
near 1 and the others near 0. It's about 30 lines of plain Rust: no library needed.

It didn't work. To find out why, each tagged track was hidden in turn, the model was fitted
without it, and we looked at where the hidden track ranked among all tracks. Barely better than
chance.

The reason is in the numbers: **3 examples, 1280 weights.** With more knobs than examples, the
fit can always find weights that put exactly the training tracks on top. They describe those
three tracks, not what they have in common. That's *overfitting*. And every untagged track was a
training "no", so the model also learned to score *them* low, including the hypnotic ones you
just hadn't tagged yet.

## What worked: the average

A **prototype**: average the examples' embeddings (each first scaled to length 1, since only the
direction matters), and score every track by how close its direction is to that average, the
cosine of the angle between them.

```rust
pub fn score(&self, x: &[f32]) -> f32 {
    let n = norm(x);
    self.weights.iter().zip(x).map(|(w, v)| w * v).sum::<f32>() / n
}
```

Nothing to fit, so nothing to overfit. A "no" moves the average away from what you rejected
(`weights −= 0.5 · average of the no's`).

## Measuring instead of guessing

The test that settled it: pretend the user tagged 3 (or 5) tracks the model calls "Techno", and
measure how well each method finds the *other* Techno tracks. The measure is **AUC**: the chance
that a random right track scores above a random wrong one. 0.5 is a coin toss, 1.0 is perfect.

| method | 3 examples | 5 examples |
|---|---|---|
| logistic regression | 0.62 | 0.70 |
| prototype (cosine to the average) | **0.82** | **0.89** |

Twenty random picks of examples each, on 57 tracks. The script is a dozen lines of numpy; the
point is to have a number before choosing.

## Where to draw the line

Cosine scores are all fairly high (tracks of one genre point roughly the same way), so "above
0.5" means nothing. The examples themselves tell us: score each example against the average of
the *others* (leave one out). A track that has the tag scores about like that, so `train` takes
the middle of those scores as the bar. It suggests at most twice as many tracks as there are
examples: you confirm a few, the average gets better, the next suggestions are better.

## When would the classifier win?

With many examples of both kinds (say 50 yes, 50 no), logistic regression can learn *which* of
the 1280 numbers matter for a tag and ignore the rest; an average can't. A tag could switch to it
once it has enough answers. Start simple, and measure before adding the clever version.

## Exercise

`more_like_this` compares one track against every other, all 1280 numbers each time. Store each
embedding already scaled to length 1 (in `sound::store`), so the cosine becomes a plain dot product,
and remove the `norm` calls from `more_like_this`. Then bump `sound::VERSION` so old embeddings are
redone. Done when `cargo test -p unz-core sound` passes and `unz sound like 42` gives the same order
as before.
