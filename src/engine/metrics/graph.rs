use std::collections::BTreeSet;

pub(super) struct GraphMetrics {
    pub fan_in: Vec<usize>,
    pub fan_out: Vec<usize>,
    pub depends_on: Vec<usize>,
    pub used_by: Vec<usize>,
    pub cycles: Vec<Vec<usize>>,
}

pub(super) fn analyze(count: usize, edges: &BTreeSet<(usize, usize)>) -> GraphMetrics {
    let mut outgoing = vec![Vec::new(); count];
    let mut incoming = vec![Vec::new(); count];
    for &(from, to) in edges {
        outgoing[from].push(to);
        incoming[to].push(from);
    }
    // Kosaraju の両パスを明示スタックで行う。全到達行列は保持しない。
    let mut seen = vec![false; count];
    let mut order = Vec::with_capacity(count);
    for start in 0..count {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut pending = vec![(start, 0)];
        while let Some((node, next)) = pending.last_mut() {
            if let Some(&child) = outgoing[*node].get(*next) {
                *next += 1;
                if !seen[child] {
                    seen[child] = true;
                    pending.push((child, 0));
                }
            } else {
                order.push(*node);
                pending.pop();
            }
        }
    }
    let mut owner = vec![usize::MAX; count];
    let mut groups = Vec::new();
    for start in order.into_iter().rev() {
        if owner[start] != usize::MAX {
            continue;
        }
        let id = groups.len();
        let mut group = Vec::new();
        let mut pending = vec![start];
        owner[start] = id;
        while let Some(node) = pending.pop() {
            group.push(node);
            for &parent in &incoming[node] {
                if owner[parent] == usize::MAX {
                    owner[parent] = id;
                    pending.push(parent);
                }
            }
        }
        group.sort_unstable();
        groups.push(group);
    }
    let mut dag = vec![BTreeSet::new(); groups.len()];
    let mut reverse = vec![BTreeSet::new(); groups.len()];
    for &(from, to) in edges {
        let (a, b) = (owner[from], owner[to]);
        if a != b {
            dag[a].insert(b);
            reverse[b].insert(a);
        }
    }
    let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
    // Kosaraju の第2パスで付けた成分 ID は元の DAG のトポロジカル順。
    let ids = 0..groups.len();
    let forward = reachable_counts(&dag, &sizes, ids.clone().rev());
    let backward = reachable_counts(&reverse, &sizes, ids);
    let mut cycles: Vec<_> = groups.into_iter().filter(|g| g.len() > 1).collect();
    cycles.sort();
    GraphMetrics {
        fan_in: incoming.iter().map(Vec::len).collect(),
        fan_out: outgoing.iter().map(Vec::len).collect(),
        depends_on: owner.iter().map(|&id| forward[id]).collect(),
        used_by: owner.iter().map(|&id| backward[id]).collect(),
        cycles,
    }
}

fn reachable_counts(
    graph: &[BTreeSet<usize>],
    sizes: &[usize],
    leaves_first: impl Iterator<Item = usize>,
) -> Vec<usize> {
    let mut seen = vec![usize::MAX; graph.len()];
    let mut counts = vec![0; graph.len()];
    let mut pending = std::collections::VecDeque::new();
    for start in leaves_first {
        // 行き先が1つなら到達集合が重ならず、計算済みの件数をそのまま足せる。
        if graph[start].len() <= 1 {
            counts[start] = sizes[start] + graph[start].first().map_or(0, |&child| counts[child]);
            continue;
        }
        // 分岐を幅優先で辿り、合流点の先をまとめて数える。
        let mut smallest = usize::MAX;
        seen[start] = start;
        pending.push_back(start);
        while let Some(node) = pending.pop_front() {
            #[cfg(test)]
            tests::BRANCH_VISITS.set(tests::BRANCH_VISITS.get() + 1);
            if node != start {
                // 縮約した DAG では辺を進むと到達数が必ず減る。残りがこの頂点だけで、
                // その到達数が集計済みの最小値以下なら、その先に集計済みの頂点はない。
                if pending.is_empty() && counts[node] <= smallest {
                    counts[start] += counts[node];
                    break;
                }
                smallest = smallest.min(counts[node]);
            }
            counts[start] += sizes[node];
            for &child in &graph[node] {
                if seen[child] != start {
                    seen[child] = start;
                    pending.push_back(child);
                }
            }
        }
    }
    counts
}

pub(super) fn representative_cycles(
    count: usize,
    groups: &[Vec<usize>],
    edges: &BTreeSet<(usize, usize)>,
) -> anyhow::Result<Vec<Vec<(usize, usize)>>> {
    let mut outgoing = vec![Vec::new(); count];
    for &(a, b) in edges {
        outgoing[a].push(b);
    }
    let mut owners = vec![usize::MAX; count];
    for (id, group) in groups.iter().enumerate() {
        for &node in group {
            owners[node] = id;
        }
    }
    let mut parents = vec![usize::MAX; count];
    let mut cycles = Vec::new();
    for (id, group) in groups.iter().enumerate() {
        let start = group[0];
        let &next = outgoing[start]
            .iter()
            .find(|&&to| owners[to] == id)
            .ok_or_else(|| anyhow::anyhow!("No edge inside a cyclic component"))?;
        let mut pending = std::collections::VecDeque::from([next]);
        parents[next] = next;
        while let Some(node) = pending.pop_front() {
            if node == start {
                break;
            }
            for &child in &outgoing[node] {
                if owners[child] == id && parents[child] == usize::MAX {
                    parents[child] = node;
                    pending.push_back(child);
                }
            }
        }
        if parents[start] == usize::MAX {
            anyhow::bail!("No representative cycle found");
        }
        let mut tail = vec![start];
        let mut current = start;
        while current != next {
            current = parents[current];
            tail.push(current);
        }
        tail.reverse();
        let nodes: Vec<_> = std::iter::once(start).chain(tail).collect();
        cycles.push(nodes.windows(2).map(|pair| (pair[0], pair[1])).collect());
    }
    Ok(cycles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_diamond_cycle_and_isolated() {
        let edges = BTreeSet::from([(0, 1), (0, 2), (1, 3), (2, 3), (3, 1)]);
        let result = analyze(5, &edges);
        assert_eq!(result.depends_on, [4, 2, 3, 2, 1]);
        assert_eq!(result.used_by, [1, 4, 2, 4, 1]);
        assert_eq!(result.cycles, [vec![1, 3]]);
        assert_eq!(result.fan_in, [0, 2, 1, 2, 0]);
        assert!(analyze(0, &BTreeSet::new()).cycles.is_empty());
    }

    #[test]
    fn graph_counts_shared_suffix_with_weighted_components() {
        let edges = BTreeSet::from([
            (0, 1),
            (1, 0),
            (1, 2),
            (1, 3),
            (2, 4),
            (3, 4),
            (4, 5),
            (5, 4),
            (5, 6),
            (6, 7),
        ]);
        let graph = analyze(8, &edges);
        assert_eq!(graph.depends_on, [8, 8, 5, 5, 4, 4, 2, 1]);
        assert_eq!(graph.used_by, [2, 2, 3, 3, 6, 6, 7, 8]);
    }

    thread_local! {
        pub(super) static BRANCH_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn graph_reuses_reachability_after_repeated_joins() {
        let diamonds = 200;
        let edges = (0..diamonds)
            .flat_map(|i| {
                let a = i * 3;
                [(a, a + 1), (a, a + 2), (a + 1, a + 3), (a + 2, a + 3)]
            })
            .collect();
        let count = diamonds * 3 + 1;
        BRANCH_VISITS.set(0);
        let result = analyze(count, &edges);
        assert_eq!(result.depends_on[0], count);
        assert_eq!(result.used_by[count - 1], count);
        let visits = BRANCH_VISITS.get();
        assert!(visits <= 8 * diamonds, "{visits} visits");
    }

    #[test]
    fn graph_late_branch_cannot_reuse_an_already_counted_suffix() {
        // 1 → 4 の後で 2 → 3 → 4 を辿る。残りが 3 だけでも 4 はすでに集計済み。
        let graph = [
            BTreeSet::from([1, 2]),
            BTreeSet::from([4]),
            BTreeSet::from([3]),
            BTreeSet::from([4]),
            BTreeSet::new(),
        ];
        assert_eq!(
            reachable_counts(&graph, &[1, 1, 1, 1, 2], (0..5).rev()),
            [6, 3, 4, 3, 2]
        );
    }

    #[test]
    fn graph_deep_cycle_uses_no_recursion() {
        let count = 20_000;
        let edges = (0..count).map(|i| (i, (i + 1) % count)).collect();
        let result = analyze(count, &edges);
        assert_eq!(result.cycles.len(), 1);
        assert_eq!(result.depends_on, vec![count; count]);
        assert_eq!(result.used_by, vec![count; count]);
        let witnesses = representative_cycles(count, &result.cycles, &edges).unwrap();
        assert_eq!(witnesses[0].len(), count);
    }

    #[test]
    fn graph_matches_independent_matrix_oracle_for_all_four_node_graphs() {
        let possible: Vec<_> = (0..4)
            .flat_map(|a| (0..4).filter(move |&b| a != b).map(move |b| (a, b)))
            .collect();
        for mask in 0..(1_u32 << possible.len()) {
            let edges: BTreeSet<_> = possible
                .iter()
                .enumerate()
                .filter_map(|(bit, &edge)| (mask & (1 << bit) != 0).then_some(edge))
                .collect();
            let result = analyze(4, &edges);
            let witnesses = representative_cycles(4, &result.cycles, &edges).unwrap();
            assert_eq!(witnesses.len(), result.cycles.len());
            for witness in witnesses {
                assert_eq!(witness.first().unwrap().0, witness.last().unwrap().1);
                assert!(witness.iter().all(|edge| edges.contains(edge)));
                assert!(witness.windows(2).all(|pair| pair[0].1 == pair[1].0));
            }
            let mut reachable = [[false; 4]; 4];
            for (id, row) in reachable.iter_mut().enumerate() {
                row[id] = true;
            }
            for &(a, b) in &edges {
                reachable[a][b] = true;
            }
            for via in 0..4 {
                for from in 0..4 {
                    for to in 0..4 {
                        reachable[from][to] |= reachable[from][via] && reachable[via][to];
                    }
                }
            }
            for a in 0..4 {
                assert_eq!(
                    result.depends_on[a],
                    reachable[a].iter().filter(|&&v| v).count()
                );
                assert_eq!(
                    result.used_by[a],
                    reachable.iter().filter(|row| row[a]).count()
                );
                for (b, row) in reachable.iter().enumerate() {
                    if a != b {
                        assert_eq!(
                            result
                                .cycles
                                .iter()
                                .any(|group| group.contains(&a) && group.contains(&b)),
                            reachable[a][b] && row[a],
                            "mask={mask}, pair=({a},{b})"
                        );
                    }
                }
            }
        }
    }
}
