pub fn calculate_mmr(
    candidates: &[(u64, Vec<f32>, f32)], // (id, vector, similarity_to_query)
    lambda: f32,
    k: usize,
) -> Vec<u64> {
    let mut selected_indices = Vec::new();
    let mut selected_ids = Vec::new();

    if candidates.is_empty() {
        return selected_ids;
    }

    // Step 1: Select the candidate with the highest query similarity as the first item
    let mut best_idx = 0;
    let mut best_score = f32::MIN;
    for (i, &(_, _, sim)) in candidates.iter().enumerate() {
        if sim > best_score {
            best_score = sim;
            best_idx = i;
        }
    }
    selected_indices.push(best_idx);
    selected_ids.push(candidates[best_idx].0);

    // Step 2: Iteratively select the remaining k-1 items
    while selected_indices.len() < k && selected_indices.len() < candidates.len() {
        let mut best_next_idx = None;
        let mut best_mmr = f32::MIN;

        for (i, &(_, ref cand_vec, sim_q)) in candidates.iter().enumerate() {
            if selected_indices.contains(&i) {
                continue;
            }

            // Find the maximum similarity between candidate i and any already selected candidate j
            let mut max_sim_selected = f32::MIN;
            for &sel_idx in &selected_indices {
                let sim_sel = cosine_similarity(cand_vec, &candidates[sel_idx].1);
                if sim_sel > max_sim_selected {
                    max_sim_selected = sim_sel;
                }
            }

            // MMR formula score
            let mmr_score = lambda * sim_q - (1.0 - lambda) * max_sim_selected;
            if mmr_score > best_mmr {
                best_mmr = mmr_score;
                best_next_idx = Some(i);
            }
        }

        if let Some(next_idx) = best_next_idx {
            selected_indices.push(next_idx);
            selected_ids.push(candidates[next_idx].0);
        } else {
            break;
        }
    }

    selected_ids
}

pub fn cosine_similarity(v1: &[f32], v2: &[f32]) -> f32 {
    if v1.len() != v2.len() || v1.is_empty() {
        return 0.0;
    }

    let mut dot_product = 0.0;
    let mut norm_a = 0.0;
    let mut norm_b = 0.0;

    for i in 0..v1.len() {
        dot_product += v1[i] * v2[i];
        norm_a += v1[i] * v1[i];
        norm_b += v2[i] * v2[i];
    }

    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }

    dot_product / (norm_a.sqrt() * norm_b.sqrt())
}
