use qsync_core::ChunkPlan;

#[test]
fn plan_covers_file_without_gaps() {
    let plan = ChunkPlan::new(100 * 1024 * 1024 + 7, 16 * 1024 * 1024).unwrap();
    let chunks: Vec<_> = plan.iter().collect();
    assert_eq!(chunks.len() as u64, plan.chunk_count());

    let mut expected_offset = 0;
    for chunk in chunks {
        assert_eq!(chunk.offset, expected_offset);
        expected_offset += chunk.length as u64;
    }
    assert_eq!(expected_offset, plan.file_size());
}
