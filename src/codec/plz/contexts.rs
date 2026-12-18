//! Group predecessor bytes by the extra bits needed to share a model.
use super::log_cost;

pub(super) fn cluster(contexts: &[u8], symbols: &[u8], size: usize) -> [u8; 256] {
    let _timer = super::encoder::CLUSTER.time();
    let mut rows = vec![[0u32; 256]; 256];
    let mut total = [0u32; 256];
    let mut used: Vec<Vec<usize>> = vec![Vec::new(); 256];
    // Bound the clustering cost for multi-block models. Frequency
    // normalization still uses every symbol in every block.
    let step = symbols.len().div_ceil(1 << 20).max(1);
    for (&p, &c) in contexts.iter().zip(symbols).step_by(step) {
        let (p, c) = (p as usize, c as usize);
        if rows[p][c] == 0 {
            used[p].push(c);
        }
        rows[p][c] += 1;
        total[p] += 1;
    }
    // The shared-bin contribution cancels for every symbol present in
    // only one row. Visit the smaller support for each pair.
    let scores: Vec<_> = (0..=symbols.len().div_ceil(step) as u32)
        .map(|n| if n == 0 { 0 } else { n * log_cost(n) as u32 })
        .collect();
    let merge =
        |i: usize, j: usize, rows: &[[u32; 256]], used: &[Vec<usize>], total: &[u32; 256]| {
            let (i, j) = if used[i].len() < used[j].len() {
                (i, j)
            } else {
                (j, i)
            };
            let change = |x: u32, y: u32| {
                scores[(x + y) as usize] as i32
                    - scores[x as usize] as i32
                    - scores[y as usize] as i32
            };
            let mut c = change(total[i], total[j]);
            for &b in &used[i] {
                let y = rows[j][b];
                if y != 0 {
                    c -= change(rows[i][b], y);
                }
            }
            c
        };
    let mut ids: Vec<usize> = (0..256).filter(|&i| total[i] > 0).collect();
    let mut map: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut pair = vec![i32::MAX; 65536];
    let mut minima = [(i32::MAX, 0); 256];
    for (k, &i) in ids.iter().enumerate() {
        for &j in &ids[..k] {
            let cost = merge(i, j, &rows, &used, &total);
            pair[i * 256 + j] = cost;
            minima[i] = minima[i].min((cost, j));
        }
    }
    while ids.len() > size {
        let (_, i, j) = ids
            .iter()
            .map(|&i| (minima[i].0, i, minima[i].1))
            .min()
            .unwrap();
        for b in std::mem::take(&mut used[i]) {
            if rows[j][b] == 0 {
                used[j].push(b);
            }
            rows[j][b] += rows[i][b];
        }
        total[j] += total[i];
        ids.retain(|&k| k != i);
        for v in &mut map {
            if *v == i as u8 {
                *v = j as u8;
            }
        }
        for &k in &ids {
            if j != k {
                pair[j.max(k) * 256 + j.min(k)] = merge(j, k, &rows, &used, &total);
            }
        }
        for (at, &k) in ids.iter().enumerate() {
            if k == j || minima[k].1 == i || minima[k].1 == j {
                minima[k] = ids[..at]
                    .iter()
                    .map(|&p| (pair[256 * k + p], p))
                    .min()
                    .unwrap_or((i32::MAX, 0));
            } else if k > j {
                minima[k] = minima[k].min((pair[256 * k + j], j));
            }
        }
    }
    let mut index = [0u8; 256];
    for (i, &j) in ids.iter().enumerate() {
        index[j] = i as u8;
    }
    map.map(|x| index[x as usize])
}
