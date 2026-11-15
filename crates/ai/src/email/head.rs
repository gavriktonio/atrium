//! Step 2's head: multinomial logistic regression over an email's
//! embedding, one weight row per [`Leaf`]. Trained by full-batch gradient
//! descent with L2 regularisation and per-row weights (corrections count
//! more), in a second or two for a few thousand rows.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Leaf;

/// Below this chance of needing the recipient, the head skips the email.
pub const SKIP_BELOW: f32 = 0.25;
/// Above it, the email goes straight to extraction.
pub const ACT_ABOVE: f32 = 0.75;
/// A head is used only once its held-out accuracy reaches this.
pub const TRUST_ACCURACY: f32 = 0.8;
/// Fewest rows to train on, and fewest of each side.
pub const MIN_ROWS: usize = 40;
pub const MIN_PER_SIDE: usize = 5;

const EPOCHS: usize = 150;
const LEARNING_RATE: f32 = 0.5;
const L2: f32 = 1e-4;

/// One training example.
#[derive(Debug, Clone)]
pub struct Row {
    pub x: Vec<f32>,
    pub leaf: Leaf,
    pub weight: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Head {
    pub dims: usize,
    /// `weights[k]` is the row for `Leaf::ALL[k]`.
    pub weights: Vec<Vec<f32>>,
    pub bias: Vec<f32>,
    pub rows: usize,
    pub trained_at: DateTime<Utc>,
    /// Accuracy on the held-out rows (actionable vs not), when there were some.
    pub holdout: Option<f32>,
}

/// The head's answer for one email.
#[derive(Debug, Clone)]
pub struct Score {
    /// One probability per `Leaf::ALL`.
    pub probs: Vec<f32>,
}

impl Score {
    pub fn p_actionable(&self) -> f32 {
        Leaf::ALL
            .iter()
            .zip(&self.probs)
            .filter(|(l, _)| l.actionable())
            .map(|(_, p)| p)
            .sum()
    }

    /// The likeliest label on the side `actionable` says.
    pub fn best(&self, actionable: bool) -> Leaf {
        Leaf::ALL
            .iter()
            .zip(&self.probs)
            .filter(|(l, _)| l.actionable() == actionable)
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(l, _)| *l)
            .expect("both sides have labels")
    }
}

fn softmax(z: &mut [f32]) {
    let max = z.iter().copied().fold(f32::MIN, f32::max);
    let mut sum = 0.0;
    for v in z.iter_mut() {
        *v = (*v - max).exp();
        sum += *v;
    }
    for v in z.iter_mut() {
        *v /= sum;
    }
}

impl Head {
    /// Whether `rows` are enough to train on.
    pub fn enough(rows: &[Row]) -> bool {
        let act = rows.iter().filter(|r| r.leaf.actionable()).count();
        rows.len() >= MIN_ROWS && act >= MIN_PER_SIDE && rows.len() - act >= MIN_PER_SIDE
    }

    pub fn train(rows: &[Row], now: DateTime<Utc>) -> Option<Head> {
        let dims = rows.first()?.x.len();
        let rows: Vec<&Row> = rows.iter().filter(|r| r.x.len() == dims).collect();
        let k = Leaf::ALL.len();
        let mut w = vec![vec![0.0f32; dims]; k];
        let mut b = vec![0.0f32; k];
        let total: f32 = rows.iter().map(|r| r.weight).sum();
        if total <= 0.0 {
            return None;
        }
        let mut gw = vec![vec![0.0f32; dims]; k];
        let mut gb = vec![0.0f32; k];
        let mut z = vec![0.0f32; k];
        for _ in 0..EPOCHS {
            gw.iter_mut()
                .for_each(|g| g.iter_mut().for_each(|v| *v = 0.0));
            gb.iter_mut().for_each(|v| *v = 0.0);
            for r in &rows {
                for c in 0..k {
                    z[c] = b[c] + w[c].iter().zip(&r.x).map(|(a, x)| a * x).sum::<f32>();
                }
                softmax(&mut z);
                let target = r.leaf.index();
                for c in 0..k {
                    let err = (z[c] - if c == target { 1.0 } else { 0.0 }) * r.weight;
                    gb[c] += err;
                    for (g, x) in gw[c].iter_mut().zip(&r.x) {
                        *g += err * x;
                    }
                }
            }
            for c in 0..k {
                b[c] -= LEARNING_RATE * gb[c] / total;
                for (wv, g) in w[c].iter_mut().zip(&gw[c]) {
                    *wv -= LEARNING_RATE * (g / total + L2 * *wv);
                }
            }
        }
        Some(Head {
            dims,
            weights: w,
            bias: b,
            rows: rows.len(),
            trained_at: now,
            holdout: None,
        })
    }

    pub fn score(&self, x: &[f32]) -> Option<Score> {
        if x.len() != self.dims {
            return None;
        }
        let mut z: Vec<f32> = self
            .weights
            .iter()
            .zip(&self.bias)
            .map(|(w, b)| b + w.iter().zip(x).map(|(a, v)| a * v).sum::<f32>())
            .collect();
        softmax(&mut z);
        Some(Score { probs: z })
    }

    /// How often it gets actionable-or-not right on `rows`.
    pub fn accuracy(&self, rows: &[Row]) -> Option<f32> {
        let scored: Vec<bool> = rows
            .iter()
            .filter_map(|r| {
                self.score(&r.x)
                    .map(|s| (s.p_actionable() >= 0.5) == r.leaf.actionable())
            })
            .collect();
        (!scored.is_empty())
            .then(|| scored.iter().filter(|ok| **ok).count() as f32 / scored.len() as f32)
    }

    /// Whether its answers may be used without asking a model.
    pub fn trusted(&self) -> bool {
        self.holdout.is_some_and(|a| a >= TRUST_ACCURACY)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Two clusters in 8 dimensions: actionable mail near one corner,
    /// newsletters near another, with a little noise.
    pub(crate) fn rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| {
                let act = i % 2 == 0;
                let mut x = vec![0.0f32; 8];
                let base = if act { 0 } else { 4 };
                x[base] = 1.0;
                x[base + 1] = 0.5;
                x[(i * 7) % 8] += 0.2;
                let norm = x.iter().map(|v| v * v).sum::<f32>().sqrt();
                x.iter_mut().for_each(|v| *v /= norm);
                Row {
                    x,
                    leaf: if act { Leaf::Ask } else { Leaf::Newsletter },
                    weight: 1.0,
                }
            })
            .collect()
    }

    #[test]
    fn learns_two_clusters() {
        let data = rows(60);
        assert!(Head::enough(&data));
        assert!(!Head::enough(&data[..10]));
        let head = Head::train(&data, Utc::now()).unwrap();
        assert_eq!(head.accuracy(&data), Some(1.0));
        let s = head.score(&data[0].x).unwrap();
        assert!(s.p_actionable() > ACT_ABOVE, "{}", s.p_actionable());
        assert_eq!(s.best(true), Leaf::Ask);
        let s = head.score(&data[1].x).unwrap();
        assert!(s.p_actionable() < SKIP_BELOW, "{}", s.p_actionable());
        assert_eq!(s.best(false), Leaf::Newsletter);
        assert!((s.probs.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        assert!(head.score(&[0.0; 3]).is_none(), "wrong size");
    }

    #[test]
    fn trust_needs_a_good_holdout() {
        let mut head = Head::train(&rows(40), Utc::now()).unwrap();
        assert!(!head.trusted());
        head.holdout = Some(0.7);
        assert!(!head.trusted());
        head.holdout = Some(0.9);
        assert!(head.trusted());
        let back: Head = serde_json::from_str(&serde_json::to_string(&head).unwrap()).unwrap();
        assert_eq!(back.weights.len(), Leaf::ALL.len());
    }
}
