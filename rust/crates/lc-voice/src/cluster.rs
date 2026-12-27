//! Offline spectral clustering. Reduce the symmetric Laplacian to tridiagonal
//! form, then solve only for its first 16 eigenpairs. Bound RAM for long meetings.
use super::{dot, normalize};
fn inner(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn unit(v: &mut [f64]) -> bool {
    let n = inner(v, v).sqrt();
    if n < 1e-14 || !n.is_finite() {
        return false;
    }
    for x in v {
        *x /= n
    }
    true
}
fn pivot(x: f64) -> f64 {
    if x.abs() < 1e-15 {
        1e-15f64.copysign(x)
    } else {
        x
    }
}
fn eigen(mut a: Vec<Vec<f64>>, stop: &dyn Fn() -> bool) -> Option<(Vec<f64>, Vec<Vec<f64>>)> {
    let n = a.len();
    let mut off = vec![0.; n];
    let mut diag = vec![0.; n];
    for i in 0..n {
        if i % 8 == 0 && stop() {
            return None;
        }
        diag[i] = a[i][i];
        let (prev, rest) = a.split_at_mut(i + 1);
        let u = &mut prev[i][i + 1..];
        if u.is_empty() {
            break;
        }
        let sign = inner(u, u).sqrt().copysign(u[0]);
        off[i] = -sign;
        u[0] += sign;
        if !unit(u) {
            u.fill(0.);
            continue;
        }
        let mut w: Vec<_> = rest.iter().map(|r| 2. * inner(&r[i + 1..], u)).collect();
        let alpha = inner(&w, u);
        for (x, t) in w.iter_mut().zip(u.iter()) {
            *x -= alpha * t
        }
        for (j, row) in rest.iter_mut().enumerate() {
            let (v, h) = (u[j], w[j]);
            for ((x, &s), &t) in row[i + 1..].iter_mut().zip(&w).zip(u.iter()) {
                *x -= v * s + h * t
            }
        }
    }
    let mut values = Vec::new();
    let mut axes: Vec<Vec<f64>> = Vec::new();
    for k in 0..16.min(n) {
        let (mut lo, mut hi) = (-1., 2. * n as f64);
        for _ in 0..64 {
            let m = (lo + hi) / 2.;
            let mut p = pivot(diag[0] - m);
            let mut negative = usize::from(p < 0.);
            for i in 1..n {
                p = pivot(diag[i] - m - off[i - 1].powi(2) / p);
                negative += usize::from(p < 0.)
            }
            if negative <= k { lo = m } else { hi = m }
        }
        values.push(hi);
        let mut x: Vec<_> = (0..n)
            .map(|i| (((k + 1) * (i + 1)) as f64 * 1.71828).sin())
            .collect();
        let mut d = diag.clone();
        for _ in 0..5 {
            let shift = hi + 1e-9;
            d[0] = pivot(diag[0] - shift);
            for i in 1..n {
                let f = off[i - 1] / d[i - 1];
                d[i] = pivot(diag[i] - shift - f * off[i - 1]);
                x[i] -= f * x[i - 1];
            }
            x[n - 1] /= d[n - 1];
            for i in (0..n - 1).rev() {
                x[i] = (x[i] - off[i] * x[i + 1]) / d[i]
            }
            for q in &axes {
                let scale = inner(&x, q);
                for (v, u) in x.iter_mut().zip(q) {
                    *v -= scale * u
                }
            }
            if !unit(&mut x) {
                return None;
            }
        }
        axes.push(x);
    }
    for x in &mut axes {
        for i in (0..n - 1).rev() {
            let u = &a[i][i + 1..];
            let v = &mut x[i + 1..];
            let s = 2. * inner(u, v);
            for (b, t) in v.iter_mut().zip(u) {
                *b -= s * t
            }
        }
    }
    Some((values, axes))
}
fn dist(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| (a - b).powi(2)).sum()
}
fn kmeans(x: &[Vec<f64>], k: usize) -> Vec<usize> {
    let n = x.len();
    let mut best = (f64::INFINITY, Vec::new());
    for seed in 0..8 {
        let mut centers = vec![x[seed * n / 8].clone()];
        while centers.len() < k {
            let far = x
                .iter()
                .max_by(|a, b| {
                    let nearest = |p: &&Vec<f64>| {
                        centers
                            .iter()
                            .map(|c| dist(p, c))
                            .fold(f64::INFINITY, f64::min)
                    };
                    nearest(a).total_cmp(&nearest(b))
                })
                .unwrap();
            centers.push(far.clone())
        }
        let mut ids = vec![usize::MAX; n];
        for _ in 0..60 {
            let mut changed = false;
            let mut next = vec![vec![0.; k]; k];
            let mut counts = vec![0; k];
            for (id, p) in ids.iter_mut().zip(x) {
                let j = (0..k)
                    .min_by(|&a, &b| dist(&centers[a], p).total_cmp(&dist(&centers[b], p)))
                    .unwrap();
                changed |= *id != j;
                *id = j;
                counts[j] += 1;
                for (v, t) in next[j].iter_mut().zip(p) {
                    *v += t
                }
            }
            if !changed {
                break;
            }
            for i in 0..k {
                if counts[i] > 0 {
                    for v in &mut next[i] {
                        *v /= counts[i] as f64
                    }
                    centers[i].clone_from(&next[i])
                }
            }
        }
        let cost = x
            .iter()
            .zip(&ids)
            .map(|(p, &id)| dist(p, &centers[id]))
            .sum();
        if cost < best.0 {
            best = (cost, ids)
        }
    }
    best.1
}
pub fn cluster(features: &[&[f32]], stop: &dyn Fn() -> bool) -> Option<Vec<u32>> {
    let count = features.len();
    if count == 0 {
        return Some(vec![]);
    }
    let n = count.min(2047);
    let sample: Vec<_> = (0..n).map(|i| features[i * count / n]).collect();
    let mut ids = if n < 20 {
        // Avoid forcing every short conversation into one identity.
        let mut reps: Vec<&[f32]> = vec![];
        sample
            .iter()
            .map(|v| {
                let best = reps
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (i, dot(r, v)))
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((i, t)) = best
                    && (t >= 0.45 || reps.len() == 15)
                {
                    return i;
                }
                reps.push(v);
                reps.len() - 1
            })
            .collect()
    } else {
        let mut a = vec![vec![0.; n]; n];
        for (i, row) in a.iter_mut().enumerate() {
            if i % 16 == 0 && stop() {
                return None;
            }
            let mut order: Vec<_> = (0..n).collect();
            for j in 0..n {
                row[j] = dot(sample[i], sample[j]) as f64
            }
            let cut = n - 6.max((0.022 * n as f64).ceil() as usize);
            order.select_nth_unstable_by(cut, |&j, &k| row[j].total_cmp(&row[k]));
            for j in &order[..cut] {
                row[*j] = 0.
            }
            row[i] = 0.;
        }
        for i in 0..n {
            for j in i + 1..n {
                let s = -(a[i][j] + a[j][i]) / 2.;
                a[i][j] = s;
                a[j][i] = s;
                a[i][i] += s.abs();
                a[j][j] += s.abs();
            }
        }
        let (v, q) = eigen(a, stop)?;
        let k = (1..v.len())
            .max_by(|&i, &j| (v[i] - v[i - 1]).total_cmp(&(v[j] - v[j - 1])))
            .unwrap();
        kmeans(
            &(0..n)
                .map(|i| q[..k].iter().map(|axis| axis[i]).collect())
                .collect::<Vec<_>>(),
            k,
        )
    };
    let centers = loop {
        let mut c = vec![vec![0.; sample[0].len()]; 1 + *ids.iter().max()?];
        for (&id, v) in ids.iter().zip(&sample) {
            for (x, t) in c[id].iter_mut().zip(*v) {
                *x += t
            }
        }
        for v in &mut c {
            normalize(v);
        }
        let mut merge = None;
        let mut best = 0.78;
        for i in 0..c.len() {
            for j in i + 1..c.len() {
                let s = dot(&c[i], &c[j]);
                if s > best {
                    best = s;
                    merge = Some((i, j))
                }
            }
        }
        let Some((i, j)) = merge else { break c };
        for v in &mut ids {
            if *v == j {
                *v = i
            } else if *v > j {
                *v -= 1
            }
        }
    };
    if count > n {
        ids = features
            .iter()
            .map(|x| {
                centers
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, dot(x, c)))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .unwrap()
                    .0
            })
            .collect()
    }
    let mut seen = Vec::new();
    Some(
        ids.into_iter()
            .map(|id| {
                if !seen.contains(&id) {
                    seen.push(id)
                }
                1 + seen.iter().position(|&i| i == id).unwrap() as u32
            })
            .collect(),
    )
}
