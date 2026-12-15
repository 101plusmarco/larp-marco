use std::collections::HashMap;

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RefKey {
    Bin(u8, V, V),
    Cast(u8, Ty, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    Gep(Ty, V, Vec<V>),
    Load(V),
}

fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
    let inst = &insts[i as usize];
    Some(match &inst.op {
        Op::Bin(op, a, b) => {
            let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            RefKey::Bin(*op as u8, a, b)
        }
        Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
        Op::Cmp(p, a, b) => RefKey::Cmp(*p, *a, *b),
        Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
        Op::Extract(a, n) => RefKey::Extract(*a, *n),
        Op::Call(f, args) => RefKey::Call(*f, args.clone()),
        Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
        Op::Load(p) => RefKey::Load(*p),
        _ => return None,
    })
}

#[test]
fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
    let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
    let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

    // Build a diverse pool of instructions covering all 8 keyable Op variants
    // (including commutative int vs non-commutative float Bin, duplicate Calls/Geps)
    // plus unkeyable Phi/Store.
    let mut insts = Vec::new();
    let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
    for round in 0..3 {
        for &a in &vals {
            for &b in &vals {
                // Commutative int Add (reversed on round 1 -> must collide!)
                let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                // Non-commutative float Add (reversed -> must NOT collide when a != b!)
                insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                // Non-commutative int Sub
                insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
            }
        }
        for k in 0..16u32 {
            insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
            insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
            insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
            insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
            insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
            insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
            insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
        }
        insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
        insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
    }

    let mut set = InstSet::default();
    let mut ref_map: HashMap<RefKey, V> = HashMap::new();
    let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    for step in 0..2_000 {
        let action = next() % 10;
        if action == 0 && !active.is_empty() && step % 37 == 0 {
            set.clear();
            ref_map.clear();
            active.clear();
            assert_eq!(set.len, 0);
        } else if action < 4 && !active.is_empty() {
            // Remove from arbitrary position to exercise backward-shift across wrap boundaries.
            let pos = (next() as usize) % active.len();
            let (hash, idx, key) = active.swap_remove(pos);
            set.remove(hash, idx);
            let removed = ref_map.remove(&key);
            assert_eq!(removed, Some(V::Inst(idx)));
            assert_eq!(set.len, ref_map.len());
        } else {
            let idx = (next() as usize % insts.len()) as u32;
            let rk = ref_key(&insts, &types, idx);
            match (set.get_or_insert(&insts, &types, idx), rk) {
                (Lookup::Unkeyable, None) => {}
                (Lookup::Hit(got), Some(key)) => {
                    assert_eq!(ref_map.get(&key).copied(), Some(got));
                }
                (Lookup::Inserted(hash), Some(key)) => {
                    assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                    active.push((hash, idx, key));
                }
                other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
            }
            assert_eq!(set.len, ref_map.len());
        }
    }
    // Drain everything in reverse (LIFO dominator-tree pattern).
    while let Some((hash, idx, key)) = active.pop() {
        set.remove(hash, idx);
        assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
    }
    assert_eq!(set.len, 0);
    assert!(ref_map.is_empty());
}

fn build_random_module(seed: u64) -> Module {
    let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };

    let mut m = Module::default();
    let void = m.void();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i32t = m.int(32);
    let f32t = m.float();
    let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
    let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let ptr_i8 = m.ptr(i8t);
    let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
    let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    let _main = m.function("main", main_ty, None, true);

    let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
    m.ptr(f_bind_ty);
    let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

    let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
    m.ptr(f_ann_ty);
    let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

    let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
    m.ptr(f_load_ty);
    let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

    let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
    m.ptr(f_store_ty);
    let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

    let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
    m.ptr(f_bin_ty);
    let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

    let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(f_wave_ty);
    let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

    // Unused function + unused constant table to exercise DEAD cleanup.
    let f_dead_ty = m.func_ty(i32t, vec![i32t]);
    m.ptr(f_dead_ty);
    let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
    let arr_ty = m.array(4, i32t);
    let c0 = m.i32(0);
    let c1 = m.i32(1);
    let c2 = m.i32(2);
    let c3 = m.i32(3);
    let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
    let live_tbl = m.constant_global("live_tbl", tbl_init);
    let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
    let lds = m.global("lds", arr_ty, 3);

    let b_entry = m.new_block();
    let b_then = m.new_block();
    let b_else = m.new_block();
    let b_join = m.new_block();
    let b_loop = m.new_block();
    let b_exit = m.new_block();

    let slot = m.i32(u32::from(SLOT_TABLES));
    let space = m.i32(ROOT_CBV_SPACE);
    let srv_cls = m.i8(0);
    let uav_cls = m.i8(1);
    let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
    let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
    let c11 = m.i32(11);
    let c16 = m.i32(16);
    let op_bind = m.i32(217);
    let op_ann = m.i32(216);
    let op_load = m.i32(139);
    let op_store = m.i32(140);
    let op_bin = m.i32(40);
    let op_wave = m.i32(118);
    let b_false = m.bool(false);
    let props = m.aggregate(props_ty, &[c11, c0]);
    let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
    let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
    let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
    let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

    let undef = m.undef(i32t);
    let mask15 = m.i8(15);
    let four = m.i32(4);
    let mut pool: Vec<V> = vec![c0, c1, c2, c3];

    // Entry: fixed loads, ALU, branch facts (And / Cmp).
    for k in 0..8 {
        let off = m.i32(((next() % 4) as u32) * 4);
        let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
        let v = m.extract(b_entry, r, (k % 4) as u32);
        pool.push(v);
    }
    let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
    let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
    let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
    m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

    // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
    let mut branch_out = [c0; 2];
    for (bi, &blk) in [b_then, b_else].iter().enumerate() {
        let mut local = pool.clone();
        for _ in 0..24 {
            let a = local[next() as usize % local.len()];
            let b = local[next() as usize % local.len()];
            let v = match next() % 8 {
                0 => m.bin(blk, Bin::Add, a, b),
                1 => m.bin(blk, Bin::Xor, a, b),
                2 => m.bin(blk, Bin::And, a, b),
                3 => {
                    let f = m.cast(blk, Cast::Bitcast, a, f32t);
                    m.cast(blk, Cast::Bitcast, f, i32t)
                }
                4 => {
                    let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                    m.select(blk, c, a, b)
                }
                5 => {
                    let off = m.i32(((next() % 4) as u32) * 4);
                    let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                    m.extract(blk, r, 0)
                }
                6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                _ => {
                    let p = m.element(blk, live_tbl, c1);
                    m.load(blk, p)
                }
            };
            local.push(v);
        }
        let last_v = *local.last().unwrap();
        let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
        let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
        let sum = m.bin(blk, Bin::Add, w1, w2);
        if bi == 0 && seed.is_multiple_of(2) {
            let p = m.element(blk, lds, c0);
            m.store(blk, p, sum);
        }
        branch_out[bi] = sum;
        m.terminate(blk, Term::Br(b_join));
    }

    // Duplicate phis in join block -> REUSE deduplicates them.
    let p1 = m.phi(b_join, i32t);
    let p2 = m.phi(b_join, i32t);
    m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
    m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
    let joined = m.bin(b_join, Bin::Add, p1, p2);
    // Constant branch on some seeds to exercise prune().
    if seed.is_multiple_of(3) {
        let always = m.bool(true);
        m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
    } else {
        m.terminate(b_join, Term::Br(b_loop));
    }

    // Loop with induction phi + invariant table read.
    let l_phi = m.phi(b_loop, i32t);
    let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
    let inv_v = m.extract(b_loop, inv_r, 0);
    let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
    let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
    m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
    m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

    let exit_phi = m.phi(b_exit, i32t);
    if seed.is_multiple_of(3) {
        m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
    } else {
        m.set_phi(exit_phi, vec![(l_next, b_loop)]);
    }
    m.call(
        b_exit,
        f_store,
        vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
    );
    m.terminate(b_exit, Term::Ret);
    m
}

#[test]
fn optimise_usage_and_write_are_deterministic_across_random_modules() {
    for seed in 0..50u64 {
        let mut m1 = build_random_module(seed);
        let mut m2 = build_random_module(seed);
        m1.optimise(ALL);
        m2.optimise(ALL);
        assert_eq!(m1.usage(), m2.usage());
        m1.single_latches();
        m2.single_latches();
        let b1 = m1.write();
        let b2 = m2.write();
        assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
        assert!(b1.starts_with(b"BC\xC0\xDE"));
        // Unused helper function & unused constant table must be dropped.
        assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
        assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
    }
}

#[test]
#[ignore = "release microbenchmark"]
fn benchmark_bitcode_opt_and_write() {
    use std::hint::black_box;
    use std::time::Instant;

    // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
    let mut digest = blake3::Hasher::new();
    for seed in 0..50u64 {
        let mut m = build_random_module(seed);
        m.optimise(ALL);
        let u = m.usage();
        m.single_latches();
        let bytes = m.write();
        digest.update(&[
            u8::from(u.wave_ops),
            u8::from(u.int64),
            u8::from(u.typed_uav_loads),
            u8::from(u.heap_views),
            u8::from(u.heap_samplers),
            u8::from(u.atomic64),
        ]);
        digest.update(&(bytes.len() as u64).to_le_bytes());
        digest.update(&bytes);
    }
    println!("50-module blake3={}", digest.finalize().to_hex());

    // 2) Benchmark building + optimising + writing 2,000 complex modules.
    let t0 = Instant::now();
    let mut total_bytes = 0usize;
    for seed in 0..2_000u64 {
        let mut m = build_random_module(seed);
        m.optimise(ALL);
        let _ = black_box(m.usage());
        m.single_latches();
        total_bytes += black_box(m.write()).len();
    }
    let elapsed_mod = t0.elapsed();

    // 3) Benchmark large single-shader lowering + opt + write (200 shaders × 400 loop steps).
    let mut big_digest = blake3::Hasher::new();
    let t1 = Instant::now();
    let mut big_bytes = 0usize;
    for k in 0..200u32 {
        let mut s = crate::emit::shader::Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(15);
        let four = s.m.i32(4);
        let mut acc = s.m.i32(k);
        for step in 0..400u32 {
            let off = s.m.i32((step % 32) * 4);
            let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
            let v0 = s.m.extract(b, r, 0);
            let v1 = s.m.extract(b, r, 1);
            let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
            let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
            let sum = s.m.bin(b, Bin::Add, m0, m1);
            acc = s.m.bin(b, Bin::Xor, acc, sum);
        }
        let out_off = s.m.i32(0);
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
        s.m.terminate(b, Term::Ret);
        let dxil = black_box(s.finish());
        if k < 4 {
            big_digest.update(&dxil);
        }
        big_bytes += dxil.len();
    }
    let elapsed_big = t1.elapsed();
    println!("large-shader blake3={}", big_digest.finalize().to_hex());

    println!(
        "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
        elapsed_mod.as_secs_f64() * 1e3
    );
    println!(
        "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
        elapsed_big.as_secs_f64() * 1e3
    );
}

struct Kit {
    m: Module,
    b: usize,
    reads: V,
    writes: V,
}

fn kit() -> Kit {
    let mut m = Module::default();
    let i32t = m.int(32);
    let void = m.void();
    let fty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(fty);
    let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
    let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    let b = m.new_block();
    Kit {
        m,
        b,
        reads,
        writes,
    }
}

fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
    m.blocks[b]
        .body
        .iter()
        .filter_map(|&i| match &m.insts[i as usize].op {
            Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                Some(args.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn simplify_cfg_coalesces_chains_dead_diamonds_and_unlocks_cross_block_loads() {
    // 1. Chain `entry -> b1 -> b2` with chained single-pred phis and duplicate
    //    shared loads after an LDS store: coalescing into `entry` unlocks
    //    within-block `LOADS` reuse across the former block boundary.
    let mut k = kit();
    let i32t = k.m.int(32);
    let arr = k.m.array(4, i32t);
    let lds = k.m.global("lds", arr, 3);
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let (b1, b2) = (k.m.new_block(), k.m.new_block());

    let ptr0 = k.m.element(k.b, lds, k0);
    let ld0 = k.m.load(k.b, ptr0);
    k.m.store(k.b, ptr0, ld0);
    k.m.terminate(k.b, Term::Br(b1));

    let p1 = k.m.phi(b1, i32t);
    k.m.set_phi(p1, vec![(ld0, k.b)]);
    let ld1 = k.m.load(b1, ptr0);
    k.m.terminate(b1, Term::Br(b2));

    let p2 = k.m.phi(b2, i32t);
    k.m.set_phi(p2, vec![(p1, b1)]);
    let ld2 = k.m.load(b2, ptr0);
    let sum = k.m.bin(b2, Bin::Add, p2, ld1);
    let sum2 = k.m.bin(b2, Bin::Add, sum, ld2);
    k.m.call(b2, k.writes, vec![sum2, k1]);
    k.m.terminate(b2, Term::Ret);

    k.m.optimise(FOLD | REUSE | LOADS | DEAD);
    let reached = k.m.reached();
    assert_eq!(reached.iter().filter(|&&r| r).count(), 1);
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
    let load_count = k.m.blocks[k.b]
        .body
        .iter()
        .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Load(_)))
        .count();
    assert_eq!(load_count, 2, "cross-block duplicate LDS load after store must reuse");
    k.m.write();

    // 2. Empty dead diamond collapses completely into a single straight-line block.
    let mut m = Module::default();
    let i32t = m.int(32);
    let void = m.void();
    let fty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(fty);
    let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
    let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);
    let b = m.new_block();
    let (one, two) = (m.i32(1), m.i32(2));
    let x = m.call(b, reads, vec![one, one]);
    let y = m.call(b, reads, vec![two, two]);
    let c = m.cmp(b, pred::IULT, x, y);
    let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
    m.terminate(b, Term::CondBr(c, then, other));
    let _dead_then = m.bin(then, Bin::Add, x, y);
    let _dead_other = m.bin(other, Bin::Xor, x, y);
    m.terminate(then, Term::Br(join));
    m.terminate(other, Term::Br(join));
    let p = m.phi(join, i32t);
    m.set_phi(p, vec![(x, then), (x, other)]);
    m.call(join, writes, vec![p, y]);
    m.terminate(join, Term::Ret);
    m.optimise(ALL);
    assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1);
    assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
    assert_eq!(stores(&m, b), [[x, y]]);
    m.write();

    // 3. Negative controls: live loop header and degenerate dead phi cycle.
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
    let (head, pre, dead_cyc, exit) =
        (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
    k.m.terminate(k.b, Term::Br(head));
    let iv = k.m.phi(head, i32t);
    let next = k.m.bin(head, Bin::Add, iv, k1);
    let more = k.m.cmp(head, pred::IULT, next, k4);
    k.m.terminate(head, Term::CondBr(more, head, pre));
    k.m.set_phi(iv, vec![(k0, k.b), (next, head)]);
    k.m.call(pre, k.writes, vec![next, k0]);
    k.m.terminate(pre, Term::Br(dead_cyc));
    let ca = k.m.phi(dead_cyc, i32t);
    let cb = k.m.phi(dead_cyc, i32t);
    k.m.set_phi(ca, vec![(cb, pre)]);
    k.m.set_phi(cb, vec![(ca, pre)]);
    k.m.call(dead_cyc, k.writes, vec![next, k1]);
    k.m.terminate(dead_cyc, Term::Br(exit));
    k.m.terminate(exit, Term::Ret);
    // Without DEAD first, dead phi cycle prevents merging `dead_cyc` into `pre`.
    k.m.optimise(FOLD);
    assert!(matches!(k.m.blocks[pre].term, Some(Term::Br(t)) if t == dead_cyc));
    assert!(!k.m.blocks[dead_cyc].phis.is_empty());
    k.m.write();
    // With FULL passes, `drop_dead_insts` clears the dead cycle and coalesces cleanly.
    k.m.optimise(ALL);
    assert!(matches!(k.m.blocks[pre].term, Some(Term::Ret)));
    assert_eq!(stores(&k.m, pre), [[next, k0], [next, k1]]);
    k.m.write();
}

#[test]
fn simplify_cfg_resolves_descending_block_phi_chain() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (one, two) = (k.m.i32(1), k.m.i32(2));
    let x_val = k.m.call(k.b, k.reads, vec![one, one]);
    let y_val = k.m.call(k.b, k.reads, vec![two, two]);
    let cond = k.m.cmp(k.b, pred::IULT, x_val, y_val);
    // Blocks in non-topological index order: chain `x(3) -> a(1) -> b(2)`.
    let a = k.m.new_block(); // 1
    let b = k.m.new_block(); // 2
    let x = k.m.new_block(); // 3
    let alt = k.m.new_block(); // 4
    k.m.terminate(k.b, Term::CondBr(cond, x, alt));
    k.m.call(alt, k.writes, vec![y_val, one]);
    k.m.terminate(alt, Term::Ret);

    // Allocate `p_b` before `p_a` so `p_b < p_a` in `insts`.
    let p_b = k.m.phi(b, i32t);
    let p_a = k.m.phi(a, i32t);
    k.m.set_phi(p_a, vec![(x_val, x)]);
    k.m.set_phi(p_b, vec![(p_a, a)]);

    k.m.terminate(x, Term::Br(a));
    k.m.terminate(a, Term::Br(b));
    k.m.call(b, k.writes, vec![p_b, two]);
    k.m.terminate(b, Term::Ret);

    k.m.optimise(FOLD | DEAD);
    let reached = k.m.reached();
    assert!(!reached[a] && !reached[b], "a and b must coalesce into x");
    assert!(reached[x]);
    assert!(matches!(k.m.blocks[x].term, Some(Term::Ret)));
    assert_eq!(stores(&k.m, x), [[x_val, two]]);
    k.m.write();
}

#[test]
fn simplify_cfg_prune_then_coalesce_resolves_phi_via_repl() {
    // Exercises `prune()` -> `simplify_cfg` coalesce `repl` rewriting in one round.
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
    let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
    let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
    let true_k = k.m.bool(true);
    // Descending block indices: exit(3) -> alt(2) -> join `j`(1), dead `o`(4).
    let j = k.m.new_block(); // 1
    let alt = k.m.new_block(); // 2
    let exit = k.m.new_block(); // 3
    let o = k.m.new_block(); // 4
    k.m.terminate(k.b, Term::CondBr(true_k, j, o));
    k.m.terminate(o, Term::Br(j));

    let phi = k.m.phi(j, i32t);
    k.m.set_phi(phi, vec![(v1, k.b), (v2, o)]);
    let cond_in = k.m.call(k.b, k.reads, vec![k2, k2]);
    let c = k.m.cmp(j, pred::IULT, phi, cond_in);
    k.m.terminate(j, Term::CondBr(c, exit, alt));

    k.m.call(alt, k.writes, vec![phi, k2]);
    k.m.terminate(alt, Term::Br(exit));
    let succ_phi = k.m.phi(exit, i32t);
    k.m.set_phi(succ_phi, vec![(phi, j), (k0, alt)]);
    k.m.call(exit, k.writes, vec![succ_phi, k1]);
    k.m.terminate(exit, Term::Ret);

    // Run `prune` + `simplify_cfg` directly (no `merge` beforehand) so `repl` fires.
    assert!(k.m.prune());
    assert!(k.m.simplify_cfg(None));
    let reached = k.m.reached();
    assert!(!reached[j] && !reached[o], "j must coalesce into entry after prune");
    let Some(Term::CondBr(term_c, _, _)) = k.m.blocks[k.b].term else {
        panic!("expected CondBr in entry");
    };
    let &Op::Cmp(_, ca, _) = &k.m.insts[match term_c {
        V::Inst(id) => id as usize,
        _ => panic!("expected cmp inst as condition"),
    }]
    .op
    else {
        panic!("expected cmp op");
    };
    assert_eq!(ca, v1, "cmp operand must resolve through repl to v1");
    assert_eq!(stores(&k.m, alt), [[v1, k2]], "store operand must resolve to v1");
    let Op::Phi(inc) = &k.m.insts[match succ_phi {
        V::Inst(id) => id as usize,
        _ => panic!("expected phi inst"),
    }]
    .op
    else {
        panic!("expected phi");
    };
    assert_eq!(inc, &[(v1, k.b), (k0, alt)], "successor phi must rewrite operand and block");
    k.m.write();
}

#[test]
fn simplify_cfg_condbr_same_target_agreeing_phis_folds() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k1, k1]);
    let cond = k.m.cmp(k.b, pred::IULT, x, y);
    let b = k.m.new_block();
    let z = k.m.new_block();
    let t = k.m.new_block();
    let br_c = k.m.cmp(b, pred::IULT, y, k2);
    k.m.terminate(k.b, Term::CondBr(cond, b, z));
    k.m.terminate(b, Term::CondBr(br_c, t, t));
    k.m.terminate(z, Term::Br(t));
    let p = k.m.phi(t, i32t);
    k.m.set_phi(p, vec![(x, b), (x, b), (y, z)]);
    k.m.call(t, k.writes, vec![p, k0]);
    k.m.terminate(t, Term::Ret);

    assert!(k.m.simplify_cfg(None));
    assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == t));
    let Op::Phi(inc) = &k.m.insts[match p {
        V::Inst(id) => id as usize,
        _ => panic!("expected phi"),
    }]
    .op
    else {
        panic!("expected phi op");
    };
    // `z` is a single-predecessor empty trampoline to `t` and threads to `k.b -> t`.
    assert_eq!(inc, &[(x, b), (y, k.b)]);
    k.m.write();
}

#[test]
fn simplify_cfg_condbr_same_target_disagreeing_phis_kept() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k1, k1]);
    let cond = k.m.cmp(k.b, pred::IULT, x, y);
    let b = k.m.new_block();
    let t = k.m.new_block();
    k.m.terminate(k.b, Term::Br(b));
    k.m.terminate(b, Term::CondBr(cond, t, t));
    let p = k.m.phi(t, i32t);
    k.m.set_phi(p, vec![(x, b), (y, b)]);
    k.m.call(t, k.writes, vec![p, k0]);
    k.m.terminate(t, Term::Ret);

    k.m.optimise(ALL);
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, c)) if a == t && c == t));
    let Op::Phi(inc) = &k.m.insts[match p {
        V::Inst(id) => id as usize,
        _ => panic!("expected phi"),
    }]
    .op
    else {
        panic!("expected phi op");
    };
    assert_eq!(inc.len(), 2);
    k.m.write();
}

#[test]
fn simplify_cfg_condbr_self_loop_same_target() {
    let mut k = kit();
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cond = k.m.cmp(k.b, pred::IULT, x, k1);
    let b = k.m.new_block();
    k.m.terminate(k.b, Term::Br(b));
    k.m.call(b, k.writes, vec![x, k0]);
    k.m.terminate(b, Term::CondBr(cond, b, b));

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(reached[k.b] && reached[b], "loop entry k.b and self-loop b remain distinct");
    assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == b));
    k.m.write();
}

#[test]
fn simplify_cfg_thread_into_existing_pred_target_phi_free() {
    let mut k = kit();
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k1, k1]);
    let cond = k.m.cmp(k.b, pred::IULT, x, y);
    let e = k.m.new_block();
    let t = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, e, t));
    k.m.terminate(e, Term::Br(t));
    k.m.call(t, k.writes, vec![x, k1]);
    k.m.terminate(t, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(!reached[e] && !reached[t]);
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
    assert_eq!(stores(&k.m, k.b), [[x, k1]]);
    k.m.write();
}

#[test]
fn simplify_cfg_no_thread_into_phi_target() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
    let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
    let cond = k.m.cmp(k.b, pred::IULT, v1, v2);
    let e = k.m.new_block();
    let t = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, e, t));
    k.m.terminate(e, Term::Br(t));
    let p = k.m.phi(t, i32t);
    k.m.set_phi(p, vec![(v1, e), (v2, k.b)]);
    k.m.call(t, k.writes, vec![p, k0]);
    k.m.terminate(t, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(reached[e] && reached[t], "empty edge block e must stay for t's phi");
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, b)) if a == e && b == t));
    let Op::Phi(inc) = &k.m.insts[match p {
        V::Inst(id) => id as usize,
        _ => panic!("expected phi"),
    }]
    .op
    else {
        panic!("expected phi op");
    };
    assert_eq!(inc, &[(v1, e), (v2, k.b)]);
    k.m.write();
}

#[test]
fn simplify_cfg_trampoline_cycle_terminates() {
    let mut k = kit();
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cond = k.m.cmp(k.b, pred::IULT, x, k1);
    let e1 = k.m.new_block();
    let e2 = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, e1, exit));
    k.m.terminate(e1, Term::Br(e2));
    k.m.terminate(e2, Term::Br(e1));
    k.m.call(exit, k.writes, vec![x, k0]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    let live_empty: Vec<usize> = [e1, e2].into_iter().filter(|&b| reached[b]).collect();
    assert_eq!(live_empty.len(), 1, "cycle collapses to a single self-loop block");
    let rep = live_empty[0];
    assert!(matches!(k.m.blocks[rep].term, Some(Term::Br(dst)) if dst == rep));
    k.m.write();
}

#[test]
fn simplify_cfg_trampoline_chain_descending_indices() {
    let mut k = kit();
    let (k0, k1, k2, k3, k4, k5) = (
        k.m.i32(0),
        k.m.i32(1),
        k.m.i32(2),
        k.m.i32(3),
        k.m.i32(4),
        k.m.i32(5),
    );
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let c0 = k.m.cmp(k.b, pred::IULT, x, k1);
    let c1 = k.m.cmp(k.b, pred::IULT, x, k2);
    let c2 = k.m.cmp(k.b, pred::IULT, x, k3);
    let c3 = k.m.cmp(k.b, pred::IULT, x, k4);
    let c4 = k.m.cmp(k.b, pred::IULT, x, k5);
    let e1 = k.m.new_block();
    let e2 = k.m.new_block();
    let e3 = k.m.new_block();
    let t = k.m.new_block();
    let p0 = k.m.new_block();
    let p1 = k.m.new_block();
    let p2 = k.m.new_block();
    let p3 = k.m.new_block();
    let p4 = k.m.new_block();
    // Every node in `e3 -> e2 -> e1 -> t` has `pred_count >= 2` (e3: 3, e2: 2, e1: 2, t: 2),
    // blocking Step 2 coalescing so Step 3 threads `p4`, folds `p0`/`p2`, and reaps `e3 -> e2 -> e1`.
    k.m.terminate(k.b, Term::CondBr(c0, p0, p1));
    k.m.call(p0, k.writes, vec![x, k0]);
    k.m.terminate(p0, Term::CondBr(c1, e3, e2));
    k.m.call(p1, k.writes, vec![x, k1]);
    k.m.terminate(p1, Term::CondBr(c2, p2, p3));
    k.m.call(p2, k.writes, vec![x, k2]);
    k.m.terminate(p2, Term::CondBr(c3, e3, e1));
    k.m.call(p3, k.writes, vec![x, k3]);
    k.m.terminate(p3, Term::CondBr(c4, p4, t));
    k.m.call(p4, k.writes, vec![x, k4]);
    k.m.terminate(p4, Term::Br(e3));
    k.m.terminate(e3, Term::Br(e2));
    k.m.terminate(e2, Term::Br(e1));
    k.m.terminate(e1, Term::Br(t));
    k.m.call(t, k.writes, vec![x, k0]);
    k.m.terminate(t, Term::Ret);

    assert!(k.m.simplify_cfg(None));
    let reached = k.m.reached();
    assert!(!reached[e3] && !reached[e2] && !reached[e1] && reached[t]);
    assert!(matches!(k.m.blocks[p0].term, Some(Term::Br(dst)) if dst == t));
    assert!(matches!(k.m.blocks[p2].term, Some(Term::Br(dst)) if dst == t));
    assert!(matches!(k.m.blocks[p4].term, Some(Term::Br(dst)) if dst == t));
    k.m.write();
}

#[test]
fn simplify_cfg_coalesces_latch_into_header_self_loop() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
    let h = k.m.new_block();
    let l = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::Br(h));
    let iv = k.m.phi(h, i32t);
    k.m.terminate(h, Term::Br(l));
    let next = k.m.bin(l, Bin::Add, iv, k1);
    let c = k.m.cmp(l, pred::IULT, next, k4);
    k.m.terminate(l, Term::CondBr(c, h, exit));
    k.m.set_phi(iv, vec![(k0, k.b), (next, l)]);
    k.m.call(exit, k.writes, vec![next, k0]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(reached[h] && !reached[l], "latch l must coalesce into h");
    let Op::Phi(inc) = &k.m.insts[match iv {
        V::Inst(id) => id as usize,
        _ => panic!("expected phi"),
    }]
    .op
    else {
        panic!("expected phi op");
    };
    assert_eq!(inc, &[(k0, k.b), (next, h)]);
    k.m.single_latches();
    k.m.write();
}

#[test]
fn simplify_cfg_ignores_unreachable_preds_fold_only_and_dead() {
    for passes in [FOLD, ALL] {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c = k.m.cmp(k.b, pred::IULT, x, k1);
        let b = k.m.new_block();
        let u1 = k.m.new_block();
        let u2 = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        let p = k.m.phi(b, i32t);
        k.m.set_phi(p, vec![(x, k.b)]);
        k.m.call(b, k.writes, vec![p, k0]);
        k.m.terminate(b, Term::Ret);
        // Unreachable cycle referencing `p` and branching into `b`.
        let bt = k.m.bool(true);
        let uc = k.m.bin(u1, Bin::Xor, c, bt);
        let _ = k.m.bin(u1, Bin::Add, p, k1);
        k.m.terminate(u1, Term::CondBr(uc, u2, b));
        k.m.terminate(u2, Term::Br(u1));

        k.m.optimise(passes);
        k.m.write();
    }
}

#[test]
fn simplify_cfg_preserves_dedicated_loop_exit() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
    let init_v = k.m.call(k.b, k.reads, vec![k0, k0]);
    let init_c = k.m.cmp(k.b, pred::IULT, init_v, k4);
    let h = k.m.new_block();
    let exit_edge = k.m.new_block();
    let other_arm = k.m.new_block();
    let multi_exit = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(init_c, h, other_arm));
    let iv = k.m.phi(h, i32t);
    let next = k.m.bin(h, Bin::Add, iv, k1);
    let cont = k.m.cmp(h, pred::IULT, next, k4);
    k.m.terminate(h, Term::CondBr(cont, h, exit_edge));
    k.m.set_phi(iv, vec![(k0, k.b), (next, h)]);
    k.m.terminate(exit_edge, Term::Br(multi_exit));
    k.m.call(other_arm, k.writes, vec![init_v, k1]);
    k.m.terminate(other_arm, Term::Br(multi_exit));
    k.m.call(multi_exit, k.writes, vec![init_v, k0]);
    k.m.terminate(multi_exit, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(reached[exit_edge], "dedicated loop exit edge must be preserved");
    assert!(matches!(k.m.blocks[h].term, Some(Term::CondBr(_, back, ex)) if back == h && ex == exit_edge));
    k.m.write();
}

#[test]
fn simplify_cfg_no_shared_latch_created() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
    let h_out = k.m.new_block();
    let h_in = k.m.new_block();
    let l_out = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::Br(h_out));

    let iv_out = k.m.phi(h_out, i32t);
    let next_out = k.m.bin(h_out, Bin::Add, iv_out, k1);
    let cond_out = k.m.cmp(h_out, pred::IULT, next_out, k4);
    k.m.terminate(h_out, Term::CondBr(cond_out, h_in, exit));
    k.m.set_phi(iv_out, vec![(k0, k.b), (next_out, l_out)]);

    let iv_in = k.m.phi(h_in, i32t);
    let next_in = k.m.bin(h_in, Bin::Add, iv_in, k1);
    let cond_in = k.m.cmp(h_in, pred::IULT, next_in, k4);
    k.m.call(h_in, k.writes, vec![iv_in, iv_out]);
    k.m.terminate(h_in, Term::CondBr(cond_in, h_in, l_out));
    k.m.set_phi(iv_in, vec![(k0, h_out), (next_in, h_in)]);

    k.m.terminate(l_out, Term::Br(h_out));
    k.m.call(exit, k.writes, vec![next_out, k0]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(ALL);
    k.m.single_latches();
    let reached = k.m.reached();
    // Ensure no single block branches back to both h_out and h_in.
    for (b, blk) in k.m.blocks.iter().enumerate() {
        if !reached[b] {
            continue;
        }
        if let Some(Term::CondBr(_, t, f)) = blk.term {
            assert!(
                !((t == h_in && f == h_out) || (t == h_out && f == h_in)),
                "block {b} must not share a latch for both loops"
            );
        }
    }
    k.m.write();
}

#[test]
fn optimise_final_dce_runs_after_last_cfg_change() {
    let mut k = kit();
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let dead_arg = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cmp = k.m.cmp(k.b, pred::IULT, dead_arg, k1);
    let e1 = k.m.new_block();
    let e2 = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cmp, e1, e2));
    k.m.terminate(e1, Term::Br(exit));
    k.m.terminate(e2, Term::Br(exit));
    k.m.call(exit, k.writes, vec![k0, k1]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(ALL);
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
    assert_eq!(stores(&k.m, k.b), [[k0, k1]]);
    assert!(
        !k.m.funcs.iter().any(|f| f.name == "dx.op.bufferLoad.i32"),
        "now-unused ReadOnly declaration must be dropped after final DCE"
    );
    k.m.write();
}

#[test]
fn optimise_single_pass_flags_do_not_panic() {
    for flag in [DEAD, FOLD, FIRST, 0] {
        let mut m = build_random_module(7);
        m.optimise(flag);
        m.write();
    }
}

#[test]
fn optimise_is_idempotent_with_cfg_simplification() {
    for seed in 0..30u64 {
        let mut m = build_random_module(seed);
        m.optimise(ALL);
        let b1 = m.write();
        m.optimise(ALL);
        let b2 = m.write();
        assert_eq!(b1, b2, "optimise(ALL) not idempotent on seed {seed}");
    }
}

#[test]
fn loads_lanes_reuse_after_coalesce_but_not_across_join() {
    let build_wave_kit = || {
        let mut k = kit();
        let i1 = k.m.int(1);
        let i32t = k.m.int(32);
        let wty = k.m.func_ty(i1, vec![i32t, i1]);
        k.m.ptr(wty);
        let wave = k.m.function("waveAnyTrue.i1", wty, Some(Attr::ReadOnly), false);
        (k, wave)
    };
    let wave_calls = |m: &Module| -> usize {
        let reached = m.reached();
        m.blocks
            .iter()
            .enumerate()
            .filter(|&(b, _)| reached[b])
            .flat_map(|(_, blk)| blk.body.iter())
            .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "waveAnyTrue.i1"))
            .count()
    };

    // 1. Coalesced `b -> b1` allows identical wave ops to merge within the combined block.
    let (mut k, wave) = build_wave_kit();
    let (k0, k1, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(101));
    let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
    let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
    let w1 = k.m.call(k.b, wave, vec![op101, bcond]);
    let b1 = k.m.new_block();
    k.m.terminate(k.b, Term::Br(b1));
    let w2 = k.m.call(b1, wave, vec![op101, bcond]);
    let s1 = k.m.select(b1, w1, k1, k0);
    let s2 = k.m.select(b1, w2, k1, k0);
    let sum = k.m.bin(b1, Bin::Add, s1, s2);
    k.m.call(b1, k.writes, vec![sum, k0]);
    k.m.terminate(b1, Term::Ret);
    k.m.optimise(ALL);
    assert_eq!(wave_calls(&k.m), 1, "wave ops must reuse once b -> b1 coalesces");
    k.m.write();

    // 2. Across a non-empty diamond join, `join` cannot reuse `b`'s wave op.
    let (mut k, wave) = build_wave_kit();
    let (k0, k1, k2, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(101));
    let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
    let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
    let w_pre = k.m.call(k.b, wave, vec![op101, bcond]);
    let (bt, bf, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
    k.m.terminate(k.b, Term::CondBr(bcond, bt, bf));
    k.m.call(bt, k.writes, vec![k1, k0]);
    k.m.terminate(bt, Term::Br(join));
    k.m.call(bf, k.writes, vec![k2, k0]);
    k.m.terminate(bf, Term::Br(join));
    let w_join = k.m.call(join, wave, vec![op101, bcond]);
    let s_pre = k.m.select(join, w_pre, k1, k0);
    let s_join = k.m.select(join, w_join, k1, k0);
    let sum = k.m.bin(join, Bin::Add, s_pre, s_join);
    k.m.call(join, k.writes, vec![sum, k1]);
    k.m.terminate(join, Term::Ret);
    k.m.optimise(ALL);
    assert_eq!(wave_calls(&k.m), 2, "wave op in join must not reuse pre-branch wave op");
    k.m.write();
}

#[test]
fn retype_float_phis_eliminates_loop_bitcasts_preserves_bits_and_validates() {
    // 1. Unit IR: i32 PHI carrying Bitcast(f32 -> i32), -0.0, denormal, and qNaN retypes to f32.
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k1, k_nzero, k_denorm, k_nan) = (
        k.m.i32(0),
        k.m.i32(1),
        k.m.i32(0x8000_0000),
        k.m.i32(0x0000_0001),
        k.m.i32(0x7fc0_0001),
    );
    let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
    let pick_nan = k.m.cmp(k.b, pred::EQ, init_bits, k0);
    let pick_denorm = k.m.cmp(k.b, pred::EQ, init_bits, k1);
    let br_nan = k.m.new_block();
    let br_other = k.m.new_block();
    let br_denorm = k.m.new_block();
    let br_nzero = k.m.new_block();
    let head = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(pick_nan, br_nan, br_other));
    k.m.terminate(br_other, Term::CondBr(pick_denorm, br_denorm, br_nzero));
    k.m.terminate(br_nan, Term::Br(head));
    k.m.terminate(br_denorm, Term::Br(head));
    k.m.terminate(br_nzero, Term::Br(head));

    let idx = k.m.phi(head, i32t);
    let f_phi = k.m.phi(head, i32t);
    let f_val = k.m.cast(head, Cast::Bitcast, f_phi, f32t);
    let one_f = k.m.f32(1.0f32.to_bits());
    let f_next = k.m.bin(head, Bin::Add, f_val, one_f);
    let f_next_i = k.m.cast(head, Cast::Bitcast, f_next, i32t);
    let next_idx = k.m.bin(head, Bin::Add, idx, k1);
    let more = k.m.cmp(head, pred::IULT, next_idx, k1);
    k.m.terminate(head, Term::CondBr(more, head, exit));
    k.m.set_phi(
        idx,
        vec![(k0, br_nan), (k0, br_denorm), (k0, br_nzero), (next_idx, head)],
    );
    k.m.set_phi(
        f_phi,
        vec![
            (k_nan, br_nan),
            (k_denorm, br_denorm),
            (k_nzero, br_nzero),
            (f_next_i, head),
        ],
    );

    let f_exit = k.m.cast(exit, Cast::Bitcast, f_phi, f32t);
    let f_exit_scaled = k.m.bin(exit, Bin::Add, f_exit, one_f);
    let f_exit_int = k.m.cast(exit, Cast::FpToSi, f_exit_scaled, i32t);
    let out_mix = k.m.bin(exit, Bin::Add, f_exit_int, idx);
    k.m.call(exit, k.writes, vec![k0, out_mix]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(FOLD | DEAD);
    let V::Inst(idx_id) = idx else { unreachable!() };
    let V::Inst(f_phi_id) = f_phi else { unreachable!() };
    assert_eq!(k.m.insts[idx_id as usize].ty, i32t, "integer induction phi stays i32");
    assert_eq!(k.m.insts[f_phi_id as usize].ty, f32t, "float loop phi must retype to f32");
    let Op::Phi(inc) = &k.m.insts[f_phi_id as usize].op else {
        panic!()
    };
    let has_bits = |bits: u32| {
        inc.iter().any(|&(v, _)| match v {
            V::Const(c) => matches!(k.m.consts[c as usize].1, Const::Float(b) if b == bits),
            _ => false,
        })
    };
    assert!(has_bits(0x7fc0_0001), "qNaN payload bit pattern must be preserved");
    assert!(has_bits(0x0000_0001), "denormal bit pattern must be preserved");
    assert!(has_bits(0x8000_0000), "-0.0 bit pattern must be preserved");
    assert!(inc.iter().any(|&(v, _)| v == f_next), "backedge must take f_next directly");

    // 2. Real Shader container validated by dxil.dll.
    let mut s = crate::emit::shader::Shader::new(false);
    s.threads = Some([1, 1, 1]);
    s.user_data = 1;
    let ud = s.user_data_handle();
    let (e, si32, sf32) = (s.entry, s.t.i32, s.t.f32);
    let cbuf_ret = s.m.named_struct("dx.types.CBufRet.f32", vec![sf32; 4]);
    let (sk0, sk1, sk4) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
    let seed_cb = s.op(e, "cbufferLoadLegacy.f32", Attr::ReadOnly, cbuf_ret, 59, &[ud, sk0]);
    let seed_f = s.m.extract(e, seed_cb, 0);
    let seed_f_i = s.m.cast(e, Cast::Bitcast, seed_f, si32);
    let head_b = s.m.new_block();
    let exit_b = s.m.new_block();
    s.m.terminate(e, Term::Br(head_b));
    let i_phi = s.m.phi(head_b, si32);
    let acc_i_phi = s.m.phi(head_b, si32);
    let acc_f = s.m.cast(head_b, Cast::Bitcast, acc_i_phi, sf32);
    let half_f = s.m.f32(0.5f32.to_bits());
    let acc_next_f = s.m.bin(head_b, Bin::Add, acc_f, half_f);
    let acc_next_i = s.m.cast(head_b, Cast::Bitcast, acc_next_f, si32);
    let i_next = s.m.bin(head_b, Bin::Add, i_phi, sk1);
    let cont = s.m.cmp(head_b, pred::IULT, i_next, sk4);
    s.m.terminate(head_b, Term::CondBr(cont, head_b, exit_b));
    s.m.set_phi(i_phi, vec![(sk0, e), (i_next, head_b)]);
    s.m.set_phi(acc_i_phi, vec![(seed_f_i, e), (acc_next_i, head_b)]);
    let final_f = s.m.cast(exit_b, Cast::Bitcast, acc_i_phi, sf32);
    let uav = s.heap_handle(exit_b, sk0, false, false, (11 | 0x1000, 0));
    let undef_f = s.m.undef(sf32);
    let undef = s.m.undef(si32);
    let mask1 = k_mask(&mut s.m);
    s.op(
        exit_b,
        "rawBufferStore.f32",
        Attr::NoUnwind,
        s.t.void,
        140,
        &[uav, sk0, undef, final_f, undef_f, undef_f, undef_f, mask1, sk4],
    );
    s.m.terminate(exit_b, Term::Ret);

    let V::Inst(acc_phi_id) = acc_i_phi else { unreachable!() };
    s.m.optimise(ALL);
    assert_eq!(s.m.insts[acc_phi_id as usize].ty, sf32);
    let mut dxil = s.finish();
    #[cfg(windows)]
    if let Some(path) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&path))
            .expect("Windows SDK dxil.dll validator should load");
        v.validate(&mut dxil).unwrap();
    }
}

fn k_mask(m: &mut Module) -> V {
    m.i8(1)
}

#[test]
fn retype_float_phis_rejects_signaling_nan_bits() {
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k1, k_snan, k_inf) = (
        k.m.i32(0),
        k.m.i32(1),
        k.m.i32(0x7f80_0001),
        k.m.i32(0x7f80_0000),
    );
    let sel_in = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cond = k.m.cmp(k.b, pred::EQ, sel_in, k0);
    let (br_a, br_b, head, exit) = (
        k.m.new_block(),
        k.m.new_block(),
        k.m.new_block(),
        k.m.new_block(),
    );
    k.m.terminate(k.b, Term::CondBr(cond, br_a, br_b));
    k.m.terminate(br_a, Term::Br(head));
    k.m.terminate(br_b, Term::Br(head));

    let idx = k.m.phi(head, i32t);
    let snan_phi = k.m.phi(head, i32t);
    let inf_phi = k.m.phi(head, i32t);
    let one_f = k.m.f32(1.0f32.to_bits());
    let snan_f = k.m.cast(head, Cast::Bitcast, snan_phi, f32t);
    let snan_next = k.m.bin(head, Bin::Add, snan_f, one_f);
    let snan_next_i = k.m.cast(head, Cast::Bitcast, snan_next, i32t);
    let inf_f = k.m.cast(head, Cast::Bitcast, inf_phi, f32t);
    let inf_next = k.m.bin(head, Bin::Add, inf_f, one_f);
    let inf_next_i = k.m.cast(head, Cast::Bitcast, inf_next, i32t);
    let next_idx = k.m.bin(head, Bin::Add, idx, k1);
    let more = k.m.cmp(head, pred::IULT, next_idx, k1);
    k.m.terminate(head, Term::CondBr(more, head, exit));
    k.m.set_phi(idx, vec![(k0, br_a), (k0, br_b), (next_idx, head)]);
    k.m.set_phi(
        snan_phi,
        vec![(k_snan, br_a), (k_inf, br_b), (snan_next_i, head)],
    );
    k.m.set_phi(
        inf_phi,
        vec![(k_inf, br_a), (k_inf, br_b), (inf_next_i, head)],
    );

    let snan_out = k.m.cast(exit, Cast::Bitcast, snan_phi, f32t);
    let inf_out = k.m.cast(exit, Cast::Bitcast, inf_phi, f32t);
    let sum_f = k.m.bin(exit, Bin::Add, snan_out, inf_out);
    let sum_i = k.m.cast(exit, Cast::FpToUi, sum_f, i32t);
    k.m.call(exit, k.writes, vec![k0, sum_i]);
    k.m.terminate(exit, Term::Ret);

    k.m.optimise(FOLD | DEAD);
    let V::Inst(snan_id) = snan_phi else { unreachable!() };
    let V::Inst(inf_id) = inf_phi else { unreachable!() };
    assert_eq!(k.m.insts[snan_id as usize].ty, i32t, "sNaN incoming phi must remain i32");
    assert_eq!(k.m.insts[inf_id as usize].ty, f32t, "Inf incoming phi may retype to f32");
    k.m.write();
}

#[test]
fn retype_float_phis_prunes_candidates_feeding_unretyped_cyclic_i32_phi() {
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let init_bits = k.m.call(k.b, k.reads, vec![k0, k0]);
    let init_f = k.m.cast(k.b, Cast::Bitcast, init_bits, f32t);
    let init_i = k.m.cast(k.b, Cast::Bitcast, init_f, i32t);

    let loop1 = k.m.new_block();
    let loop2 = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::Br(loop1));

    let idx = k.m.phi(loop1, i32t);
    let p = k.m.phi(loop1, i32t);
    let s = k.m.phi(loop1, i32t);
    let p_f = k.m.cast(loop1, Cast::Bitcast, p, f32t);
    let one_f = k.m.f32(1.0f32.to_bits());
    let p_next_f = k.m.bin(loop1, Bin::Add, p_f, one_f);
    let p_next_i = k.m.cast(loop1, Cast::Bitcast, p_next_f, i32t);
    let next_idx = k.m.bin(loop1, Bin::Add, idx, k1);
    let more1 = k.m.cmp(loop1, pred::IULT, next_idx, k1);
    k.m.terminate(loop1, Term::CondBr(more1, loop1, loop2));
    k.m.set_phi(idx, vec![(k0, k.b), (next_idx, loop1)]);
    k.m.set_phi(p, vec![(init_i, k.b), (p_next_i, loop1)]);
    k.m.set_phi(s, vec![(init_i, k.b), (p, loop1)]);

    // Cyclic `i32` consumer PHI `q` never reaches a bitcast user, so it stays `i32`.
    // `p` feeds `q`, and `s` consumes `p`; both must be pruned so no dangling `f32`
    // edge enters `q` and no unresolved `s` input remains.
    let q = k.m.phi(loop2, i32t);
    let more2 = k.m.cmp(loop2, pred::IULT, init_bits, k1);
    k.m.set_phi(q, vec![(p, loop1), (q, loop2)]);
    k.m.terminate(loop2, Term::CondBr(more2, loop2, exit));

    let p_out = k.m.cast(exit, Cast::Bitcast, p, f32t);
    let s_out = k.m.cast(exit, Cast::Bitcast, s, f32t);
    let sum_f = k.m.bin(exit, Bin::Add, p_out, s_out);
    let sum_i = k.m.cast(exit, Cast::FpToSi, sum_f, i32t);
    k.m.call(exit, k.writes, vec![k0, sum_i]);
    k.m.terminate(exit, Term::Ret);

    assert!(!k.m.retype_float_phis());
    for phi_v in [p, s, q] {
        let V::Inst(id) = phi_v else { unreachable!() };
        let phi_ty = k.m.insts[id as usize].ty;
        assert_eq!(phi_ty, i32t, "PHI {id} must stay i32");
        let Op::Phi(inc) = &k.m.insts[id as usize].op else {
            panic!()
        };
        for &(v, _) in inc {
            assert_eq!(
                k.m.type_of(v),
                phi_ty,
                "PHI {id} incoming {v:?} must match PHI type"
            );
        }
    }
    k.m.write();
}

#[test]
fn retype_float_phis_rejects_negative_and_max_payload_snan() {
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k1, one_f) = (k.m.i32(0), k.m.i32(1), k.m.f32(1.0f32.to_bits()));
    let (k_nsnan, k_msnan, k_qnan, k_ninf, k_ndenorm) = (
        k.m.i32(0xff80_0001),
        k.m.i32(0x7fbf_ffff),
        k.m.i32(0xffc0_0001),
        k.m.i32(0xff80_0000),
        k.m.i32(0x8000_0001),
    );
    let sel = k.m.call(k.b, k.reads, vec![k0, k0]);
    let c1 = k.m.cmp(k.b, pred::EQ, sel, k0);
    let b1 = k.m.new_block();
    let b2 = k.m.new_block();
    let head = k.m.new_block();
    let exit = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(c1, b1, b2));
    k.m.terminate(b1, Term::Br(head));
    k.m.terminate(b2, Term::Br(head));

    let idx = k.m.phi(head, i32t);
    let next_idx = k.m.bin(head, Bin::Add, idx, k1);
    let more = k.m.cmp(head, pred::IULT, next_idx, k1);
    k.m.set_phi(idx, vec![(k0, b1), (k0, b2), (next_idx, head)]);

    let make_loop_phi = |m: &mut Module, init_a: V, init_b: V| {
        let p = m.phi(head, i32t);
        let pf = m.cast(head, Cast::Bitcast, p, f32t);
        let next_f = m.bin(head, Bin::Add, pf, one_f);
        let next_i = m.cast(head, Cast::Bitcast, next_f, i32t);
        m.set_phi(p, vec![(init_a, b1), (init_b, b2), (next_i, head)]);
        (p, m.cast(exit, Cast::Bitcast, p, f32t))
    };

    let (p_nsnan, u_nsnan) = make_loop_phi(&mut k.m, k_nsnan, k_ninf);
    let (p_msnan, u_msnan) = make_loop_phi(&mut k.m, k_msnan, k_ninf);
    let (p_ok, u_ok) = make_loop_phi(&mut k.m, k_qnan, k_ninf);
    let (p_nd, u_nd) = make_loop_phi(&mut k.m, k_ndenorm, k_qnan);
    k.m.terminate(head, Term::CondBr(more, head, exit));

    let s1 = k.m.bin(exit, Bin::Add, u_nsnan, u_msnan);
    let s2 = k.m.bin(exit, Bin::Add, u_ok, u_nd);
    let sum = k.m.bin(exit, Bin::Add, s1, s2);
    let out_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
    k.m.call(exit, k.writes, vec![k0, out_i]);
    k.m.terminate(exit, Term::Ret);

    assert!(k.m.retype_float_phis());
    let ty_of = |v: V| -> Ty { k.m.type_of(v) };
    assert_eq!(ty_of(p_nsnan), i32t, "negative sNaN 0xff80_0001 must stay i32");
    assert_eq!(ty_of(p_msnan), i32t, "max-payload sNaN 0x7fbf_ffff must stay i32");
    assert_eq!(ty_of(p_ok), f32t, "0xffc0_0001 / 0xff80_0000 must retype to f32");
    assert_eq!(ty_of(p_nd), f32t, "0x8000_0001 / 0xffc0_0001 must retype to f32");

    let float_bits_in_phi = |phi: V| -> Vec<u32> {
        let V::Inst(id) = phi else { unreachable!() };
        let Op::Phi(inc) = &k.m.insts[id as usize].op else {
            panic!()
        };
        inc.iter()
            .filter_map(|&(v, _)| match v {
                V::Const(c) => match k.m.consts[c as usize].1 {
                    Const::Float(b) => Some(b),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    assert_eq!(float_bits_in_phi(p_ok), vec![0xffc0_0001, 0xff80_0000]);
    assert_eq!(float_bits_in_phi(p_nd), vec![0x8000_0001, 0xffc0_0001]);
    k.m.write();
}

#[test]
fn retype_float_phis_swapped_header_phis() {
    let mut results: Vec<[bool; 2]> = Vec::new();
    for p_first in [true, false] {
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let ra = k.m.call(k.b, k.reads, vec![k0, k0]);
        let rb = k.m.call(k.b, k.reads, vec![k0, k1]);
        let fa = k.m.cast(k.b, Cast::SiToFp, ra, f32t);
        let fb = k.m.cast(k.b, Cast::SiToFp, rb, f32t);
        let ba = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
        let bb = k.m.cast(k.b, Cast::Bitcast, fb, i32t);
        let l = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(l));

        let (p, q) = if p_first {
            (k.m.phi(l, i32t), k.m.phi(l, i32t))
        } else {
            let q = k.m.phi(l, i32t);
            let p = k.m.phi(l, i32t);
            (p, q)
        };
        k.m.set_phi(p, vec![(ba, k.b), (q, l)]);
        k.m.set_phi(q, vec![(bb, k.b), (p, l)]);
        let pf = k.m.cast(l, Cast::Bitcast, p, f32t);
        let qf = k.m.cast(l, Cast::Bitcast, q, f32t);
        let cnt = k.m.call(l, k.reads, vec![k1, k0]);
        let cont = k.m.cmp(l, pred::NE, cnt, k0);
        k.m.terminate(l, Term::CondBr(cont, l, exit));
        let sum = k.m.bin(exit, Bin::Add, pf, qf);
        let sum_i = k.m.cast(exit, Cast::Bitcast, sum, i32t);
        k.m.call(exit, k.writes, vec![k0, sum_i]);
        k.m.terminate(exit, Term::Ret);

        assert!(k.m.retype_float_phis());
        for phi in [p, q] {
            let V::Inst(id) = phi else { unreachable!() };
            assert_eq!(k.m.insts[id as usize].ty, f32t);
            let Op::Phi(inc) = &k.m.insts[id as usize].op else {
                panic!()
            };
            for &(v, _) in inc {
                assert_eq!(k.m.type_of(v), f32t);
            }
        }
        k.m.write();
        results.push([k.m.type_of(p) == f32t, k.m.type_of(q) == f32t]);
    }
    assert_eq!(results[0], [true, true]);
    assert_eq!(results[0], results[1]);
}

#[test]
fn retype_float_phis_duplicate_pred_entries_stay_identical() {
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k_const, k_undef) = (k.m.i32(0), k.m.i32(0x3f80_0000), k.m.undef(i32t));
    let r = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cond = k.m.cmp(k.b, pred::NE, r, k0);
    let h = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, h, h));

    let p_const = k.m.phi(h, i32t);
    let p_undef = k.m.phi(h, i32t);
    k.m.set_phi(p_const, vec![(k_const, k.b), (k_const, k.b)]);
    k.m.set_phi(p_undef, vec![(k_undef, k.b), (k_undef, k.b)]);
    let f1 = k.m.cast(h, Cast::Bitcast, p_const, f32t);
    let f2 = k.m.cast(h, Cast::Bitcast, p_undef, f32t);
    let sum = k.m.bin(h, Bin::Add, f1, f2);
    let sum_i = k.m.cast(h, Cast::Bitcast, sum, i32t);
    k.m.call(h, k.writes, vec![k0, sum_i]);
    k.m.terminate(h, Term::Ret);

    assert!(k.m.retype_float_phis());
    for phi in [p_const, p_undef] {
        let V::Inst(id) = phi else { unreachable!() };
        assert_eq!(k.m.insts[id as usize].ty, f32t);
        let Op::Phi(inc) = &k.m.insts[id as usize].op else {
            panic!()
        };
        assert_eq!(inc.len(), 2);
        assert_eq!(inc[0], inc[1], "duplicate pred entries must stay identical V");
    }
    k.m.write();
}

#[test]
fn retype_float_phis_idempotent_and_no_f32_type() {
    // 1. i32-only module (no float type registered) returns false cleanly.
    let mut k = kit();
    let i32t = k.m.int(32);
    let k0 = k.m.i32(0);
    let r = k.m.call(k.b, k.reads, vec![k0, k0]);
    let h = k.m.new_block();
    k.m.terminate(k.b, Term::Br(h));
    let p = k.m.phi(h, i32t);
    k.m.set_phi(p, vec![(r, k.b)]);
    k.m.call(h, k.writes, vec![k0, p]);
    k.m.terminate(h, Term::Ret);
    assert!(!k.m.retype_float_phis());
    k.m.write();

    // 2. Second call after retype returns false.
    let mut k2 = kit();
    let (i32t, f32t) = (k2.m.int(32), k2.m.float());
    let (k0, kf) = (k2.m.i32(0), k2.m.f32(1.0f32.to_bits()));
    let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
    let rf = k2.m.cast(k2.b, Cast::SiToFp, r, f32t);
    let rbi = k2.m.cast(k2.b, Cast::Bitcast, rf, i32t);
    let br_f = k2.m.cmp(k2.b, pred::NE, r, k0);
    let (b1, b2, j) = (k2.m.new_block(), k2.m.new_block(), k2.m.new_block());
    k2.m.terminate(k2.b, Term::CondBr(br_f, b1, b2));
    k2.m.terminate(b1, Term::Br(j));
    k2.m.terminate(b2, Term::Br(j));
    let phi = k2.m.phi(j, i32t);
    let one_bits = k2.m.i32(0x3f80_0000);
    k2.m.set_phi(phi, vec![(rbi, b1), (one_bits, b2)]);
    let used = k2.m.cast(j, Cast::Bitcast, phi, f32t);
    let sum = k2.m.bin(j, Bin::Add, used, kf);
    let sum_i = k2.m.cast(j, Cast::Bitcast, sum, i32t);
    k2.m.call(j, k2.writes, vec![k0, sum_i]);
    k2.m.terminate(j, Term::Ret);
    assert!(k2.m.retype_float_phis());
    assert!(!k2.m.retype_float_phis(), "second retype call must return false");
    k2.m.write();
}

#[test]
fn bitcast_select_fold() {
    // 1. Fold `bitcast(select(c, bc(fa), undef_i)) -> select(c, fa, undef_f)`.
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let k0 = k.m.i32(0);
    let r = k.m.call(k.b, k.reads, vec![k0, k0]);
    let cond = k.m.cmp(k.b, pred::NE, r, k0);
    let fa = k.m.cast(k.b, Cast::SiToFp, r, f32t);
    let bc_fa = k.m.cast(k.b, Cast::Bitcast, fa, i32t);
    let undef_i = k.m.undef(i32t);
    let sel = k.m.select(k.b, cond, bc_fa, undef_i);
    let bc_sel = k.m.cast(k.b, Cast::Bitcast, sel, f32t);
    let out_i = k.m.cast(k.b, Cast::FpToSi, bc_sel, i32t);
    k.m.call(k.b, k.writes, vec![k0, out_i]);
    k.m.terminate(k.b, Term::Ret);

    let V::Inst(sel_id) = bc_sel else { unreachable!() };
    k.m.optimise(FOLD | DEAD);
    assert!(matches!(
        k.m.insts[sel_id as usize].op,
        Op::Select(c, a, b) if c == cond && a == fa && matches!(b, V::Const(ci) if k.m.consts[ci as usize] == (f32t, Const::Undef))
    ));
    k.m.write();

    // 2. sNaN on second arm must refuse the fold WITHOUT leaking constants into `m.consts` from the first arm.
    let mut k2 = kit();
    let (i32t, f32t) = (k2.m.int(32), k2.m.float());
    let (k0, k_one_bits, k_snan) = (k2.m.i32(0), k2.m.i32(0x3f80_0000), k2.m.i32(0x7f80_0001));
    let r = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
    let cond = k2.m.cmp(k2.b, pred::NE, r, k0);
    let sel = k2.m.select(k2.b, cond, k_one_bits, k_snan);
    let bc_sel = k2.m.cast(k2.b, Cast::Bitcast, sel, f32t);
    let out_i = k2.m.cast(k2.b, Cast::FpToSi, bc_sel, i32t);
    k2.m.call(k2.b, k2.writes, vec![k0, out_i]);
    k2.m.terminate(k2.b, Term::Ret);

    let consts_before = k2.m.consts.len();
    let mut changed = false;
    let V::Inst(bc_id) = bc_sel else { unreachable!() };
    assert_eq!(k2.m.simplify(bc_id, &mut changed), None);
    assert!(!changed, "sNaN second arm must not fold");
    assert_eq!(
        k2.m.consts.len(),
        consts_before,
        "failed select-bitcast fold must not leak first-arm f32 constant"
    );
}

#[test]
fn umin_folding_and_blackwell_hang_guard_safety() {
    let mut k = kit();
    let i32t = k.m.int(32);
    let umin_ty = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
    k.m.ptr(umin_ty);
    let umin_fn = k.m.function("dx.op.binary.i32", umin_ty, Some(Attr::ReadNone), false);
    let op40 = k.m.i32(40);
    let k0 = k.m.i32(0);
    let k1 = k.m.i32(1);
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k0, k1]);

    let umin = |m: &mut Module, a: V, b: V| m.call(k.b, umin_fn, vec![op40, a, b]);

    // 1. UMin(const_a, const_b) -> min(a, b)
    let k500 = k.m.i32(500);
    let k100 = k.m.i32(100);
    let c_fold = umin(&mut k.m, k500, k100);

    // 2. UMin(UMin(x, 606782), 999999) -> UMin(x, 606782)
    let k606 = k.m.i32(606_782);
    let k999 = k.m.i32(999_999);
    let u1 = umin(&mut k.m, x, k606);
    let u1_outer = umin(&mut k.m, u1, k999);

    // 3. UMin(UMin(y, 999999), 606782) -> UMin(y, 606782) (inner dropped)
    let u2 = umin(&mut k.m, y, k999);
    let u2_outer = umin(&mut k.m, u2, k606);

    // 4. Provably in-range t252 offset: UMin((x >> 5) << 2, 0x7fffffc0) -> (x >> 5) << 2
    let guard = k.m.i32(0x7fff_ffc0);
    let k5 = k.m.i32(5);
    let k2 = k.m.i32(2);
    let sh5 = k.m.bin(k.b, Bin::LShr, x, k5);
    let t252_byte = k.m.bin(k.b, Bin::Shl, sh5, k2);
    let t252_clamped = umin(&mut k.m, t252_byte, guard);

    // 5. Provably in-range t253 offset: UMin(UMin(x, 2097151) << 2, 0x7fffffc0) -> UMin(x, 2097151) << 2
    let k2m = k.m.i32(2_097_151);
    let slot = umin(&mut k.m, x, k2m);
    let t253_byte = k.m.bin(k.b, Bin::Shl, slot, k2);
    let t253_clamped = umin(&mut k.m, t253_byte, guard);

    // 6. ZExt(i1) and Select of masked values <= guard
    let cmp = k.m.cmp(k.b, pred::NE, x, k0);
    let zx = k.m.cast(k.b, Cast::ZExt, cmp, i32t);
    let k32 = k.m.i32(32);
    let zx_clamped = umin(&mut k.m, zx, k32);

    // 7. NEGATIVE / BLACKWELL HANG-GUARD TESTS: MUST NOT BE REMOVED!
    let k4 = k.m.i32(4);
    // 7a. Unproven dynamic x
    let keep_dyn = umin(&mut k.m, x, guard);
    // 7b. `in_heap` `entry << 4` (unbounded shift)
    let sh4 = k.m.bin(k.b, Bin::Shl, x, k4);
    let keep_sh4 = umin(&mut k.m, sh4, guard);
    // 7c. `(x & 0x07FF_FFFF) << 4`: max is 0x7FFF_FFF0 > 0x7FFF_FFC0!
    let m27 = k.m.i32(0x07ff_ffff);
    let masked27 = k.m.bin(k.b, Bin::And, x, m27);
    let sh4_27 = k.m.bin(k.b, Bin::Shl, masked27, k4);
    let keep_27 = umin(&mut k.m, sh4_27, guard);
    // 7d. `x + 4` (can wrap past 2^32!)
    let add4 = k.m.bin(k.b, Bin::Add, x, k4);
    let keep_add4 = umin(&mut k.m, add4, guard);

    // Keep all results live via writes.
    let mut sink = c_fold;
    for v in [
        u1_outer,
        u2_outer,
        t252_clamped,
        t253_clamped,
        zx_clamped,
        keep_dyn,
        keep_sh4,
        keep_27,
        keep_add4,
    ] {
        sink = k.m.bin(k.b, Bin::Add, sink, v);
    }
    k.m.call(k.b, k.writes, vec![k0, sink]);
    k.m.terminate(k.b, Term::Ret);

    k.m.optimise(FOLD | REUSE | DEAD);

    // Count remaining UMin calls:
    // Kept: u1 (x, 606782), u2_outer (y, 606782), slot (x, 2097151),
    //       keep_dyn, keep_sh4, keep_27, keep_add4 = 7 UMin calls total!
    // Folded away: c_fold, u1_outer, u2 (inner), t252_clamped, t253_clamped, zx_clamped = 6 removed!
    let umin_calls: Vec<(V, V)> = k.m.blocks[k.b]
        .body
        .iter()
        .filter_map(|&id| match &k.m.insts[id as usize].op {
            Op::Call(f, args) => k.m.umin_args(*f, args),
            _ => None,
        })
        .collect();
    assert_eq!(
        umin_calls.len(),
        7,
        "expected exactly 7 remaining UMin calls (3 inner clamps + 4 hang guards), got {umin_calls:?}"
    );
    // Confirm all 4 Blackwell 0x7fffffc0 hang guards on unproven offsets survived!
    let guard_calls = umin_calls
        .iter()
        .filter(|&&(_, b)| k.m.int_k(b) == Some((32, 0x7fff_ffc0)))
        .count();
    assert_eq!(
        guard_calls, 4,
        "all 4 unproven 0x7fffffc0 hang guards must be preserved, got {umin_calls:?}"
    );
    // Confirm no 999_999 clamp survived.
    assert!(
        !umin_calls
            .iter()
            .any(|&(_, b)| k.m.int_k(b) == Some((32, 999_999))),
        "outer redundant 999999 clamp must be folded away"
    );
    k.m.write();
}

#[test]
fn s1b_slot_memory_fixed_cse_across_store() {
    let mut m = Module::default();
    let void = m.void();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i32t = m.int(32);
    let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
    let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let ptr_i8 = m.ptr(i8t);
    let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
    let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);

    let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
    m.ptr(f_bind_ty);
    let f_bind =
        m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);
    let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
    m.ptr(f_ann_ty);
    let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);
    let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
    m.ptr(f_load_ty);
    let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);
    let f_store_ty =
        m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
    m.ptr(f_store_ty);
    let f_store =
        m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

    let b = m.new_block();
    let slot_mem = m.i32(u32::from(SLOT_MEMORY));
    let space = m.i32(ROOT_CBV_SPACE);
    let srv_cls = m.i8(0);
    let uav_cls = m.i8(1);
    let c0 = m.i32(0);
    let c1 = m.i32(1);
    let c4 = m.i32(4);
    let c11 = m.i32(11);
    let bind_mem = m.aggregate(bind_ty, &[slot_mem, slot_mem, space, srv_cls]);
    let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
    let props = m.aggregate(props_ty, &[c11, c0]);
    let b_false = m.bool(false);
    let op_bind = m.i32(217);
    let op_ann = m.i32(216);
    let op_load = m.i32(139);
    let op_store = m.i32(140);
    let undef = m.undef(i32t);
    let mask15 = m.i8(15);

    let h_mem_raw = m.call(b, f_bind, vec![op_bind, bind_mem, slot_mem, b_false]);
    let h_mem = m.call(b, f_ann, vec![op_ann, h_mem_raw, props]);
    let h_uav_raw = m.call(b, f_bind, vec![op_bind, bind_uav, c1, b_false]);
    let h_uav = m.call(b, f_ann, vec![op_ann, h_uav_raw, props]);

    let r1 = m.call(b, f_load, vec![op_load, h_mem, c0, undef, mask15, c4]);
    let v1 = m.extract(b, r1, 0);
    m.call(b, f_store, vec![op_store, h_uav, c0, undef, v1, v1, v1, v1, mask15, c4]);
    let r2 = m.call(b, f_load, vec![op_load, h_mem, c0, undef, mask15, c4]);
    let v2 = m.extract(b, r2, 0);
    let sum = m.bin(b, Bin::Add, v1, v2);
    m.call(b, f_store, vec![op_store, h_uav, c4, undef, sum, sum, sum, sum, mask15, c4]);
    m.terminate(b, Term::Ret);

    m.optimise(FIXED | REUSE | DEAD);
    let mem_loads = m.blocks[b]
        .body
        .iter()
        .filter(|&&id| matches!(m.insts[id as usize].op, Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.rawBufferLoad.i32"))
        .count();
    assert_eq!(mem_loads, 1, "SLOT_MEMORY (t254) loads must CSE across buffer stores under FIXED");
    m.write();
}

#[test]
fn s2_select_i1_collapse_algebra_and_learn_select() {
    // 1. select i1 collapse, CondBr inversion, xor/and/or identities, pow2 udiv/urem.
    let mut k = kit();
    let i1t = k.m.int(1);
    let (k0, k1, k2, k8, k16) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(8), k.m.i32(16));
    let (bt, bf, bu) = (k.m.bool(true), k.m.bool(false), k.m.undef(i1t));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k0, k1]);
    let z = k.m.call(k.b, k.reads, vec![k1, k0]);
    let c = k.m.cmp(k.b, pred::NE, x, k0);
    let t = k.m.cmp(k.b, pred::NE, y, k0);
    let f = k.m.cmp(k.b, pred::NE, z, k0);

    let s_not = k.m.select(k.b, c, bf, bt);
    let s_and = k.m.select(k.b, c, t, bf);
    let s_or = k.m.select(k.b, c, bt, f);
    let s_undef = k.m.select(k.b, c, bu, bf);
    let s_inv = k.m.select(k.b, s_not, x, y);
    let x_dbl = k.m.bin(k.b, Bin::Xor, s_not, bt);
    let a_abs = k.m.bin(k.b, Bin::And, c, s_and);
    let a_comp = k.m.bin(k.b, Bin::And, c, s_not);
    let udiv8 = k.m.bin(k.b, Bin::UDiv, x, k8);
    let urem16 = k.m.bin(k.b, Bin::URem, x, k16);

    let pick_dbl = k.m.select(k.b, x_dbl, k1, k0);
    let pick_abs = k.m.select(k.b, a_abs, k1, k0);
    let pick_comp = k.m.select(k.b, a_comp, k1, k2);
    let pick_or = k.m.select(k.b, s_or, k1, k0);
    let pick_undef = k.m.select(k.b, s_undef, k1, k0);
    k.m.call(k.b, k.writes, vec![s_inv, udiv8]);
    k.m.call(k.b, k.writes, vec![urem16, pick_dbl]);
    k.m.call(k.b, k.writes, vec![pick_abs, pick_comp]);
    k.m.call(k.b, k.writes, vec![pick_or, pick_undef]);

    let b_then = k.m.new_block();
    let b_else = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(s_not, b_then, b_else));
    k.m.call(b_then, k.writes, vec![k1, k0]);
    k.m.terminate(b_then, Term::Ret);
    k.m.call(b_else, k.writes, vec![k2, k0]);
    k.m.terminate(b_else, Term::Ret);

    k.m.optimise(FOLD | REUSE | FACTS | DEAD);

    let inst_op = |v: V| -> &Op {
        let V::Inst(id) = v else { panic!("expected inst") };
        &k.m.insts[id as usize].op
    };
    assert!(matches!(inst_op(s_and), Op::Bin(Bin::And, a, b) if *a == c && *b == t));
    assert!(matches!(inst_op(s_or), Op::Bin(Bin::Or, a, b) if *a == c && *b == f));
    assert!(
        matches!(inst_op(s_undef), Op::Select(cond, a, b) if *cond == c && *a == bu && *b == bf),
        "select(c, undef, false) must NOT be rewritten to and"
    );
    assert!(
        matches!(inst_op(s_inv), Op::Select(cond, a, b) if *cond == c && *a == y && *b == x),
        "select(xor(c, true), x, y) must invert to select(c, y, x)"
    );
    assert!(
        matches!(inst_op(udiv8), Op::Bin(Bin::LShr, a, s) if *a == x && k.m.int_k(*s) == Some((32, 3))),
        "udiv by 8 must fold to lshr by 3"
    );
    assert!(
        matches!(inst_op(urem16), Op::Bin(Bin::And, a, m) if *a == x && k.m.int_k(*m) == Some((32, 15))),
        "urem by 16 must fold to and with 15"
    );
    assert!(
        matches!(inst_op(pick_dbl), Op::Select(cond, ..) if *cond == c),
        "xor(xor(c, true), true) must collapse to c"
    );
    assert!(
        matches!(inst_op(pick_abs), Op::Select(cond, ..) if *cond == s_and),
        "and(c, and(c, t)) must collapse to inner and"
    );
    assert_eq!(stores(&k.m, k.b)[2][1], k2, "and(c, xor(c, true)) must fold to false -> k2");
    assert!(
        matches!(k.m.blocks[k.b].term, Some(Term::CondBr(cond, a, b)) if cond == c && a == b_else && b == b_then),
        "CondBr(xor(c, true), t, f) must invert to CondBr(c, f, t)"
    );
    k.m.write();

    // 2. learn(Op::Select) with FACTS only (no FOLD rewriting Select -> And/Or).
    let mut k2_kit = kit();
    let (z0, z1, z2) = (k2_kit.m.i32(0), k2_kit.m.i32(1), k2_kit.m.i32(2));
    let (y_true, y_false) = (k2_kit.m.bool(true), k2_kit.m.bool(false));
    let a = k2_kit.m.call(k2_kit.b, k2_kit.reads, vec![z0, z0]);
    let b_val = k2_kit.m.call(k2_kit.b, k2_kit.reads, vec![z0, z1]);
    let c1 = k2_kit.m.cmp(k2_kit.b, pred::NE, a, z0);
    let t1 = k2_kit.m.cmp(k2_kit.b, pred::NE, b_val, z0);
    // select(c1, t1, false): holds == true forces c1 = true and t1 = true;
    // holds == false forces NEITHER.
    let sel_and = k2_kit.m.select(k2_kit.b, c1, t1, y_false);
    let b_true = k2_kit.m.new_block();
    let b_false = k2_kit.m.new_block();
    k2_kit.m.terminate(k2_kit.b, Term::CondBr(sel_and, b_true, b_false));

    let use_c_in_true = k2_kit.m.select(b_true, c1, z1, z0);
    let use_t_in_true = k2_kit.m.select(b_true, t1, z2, z0);
    k2_kit.m.call(b_true, k2_kit.writes, vec![use_c_in_true, use_t_in_true]);
    k2_kit.m.terminate(b_true, Term::Ret);

    let use_c_in_false = k2_kit.m.select(b_false, c1, z1, z0);
    // Also test holds == false on select(c1, true, t1) -> forces c1 = false and t1 = false.
    let sel_or = k2_kit.m.select(b_false, c1, y_true, t1);
    let b_or_t = k2_kit.m.new_block();
    let b_or_f = k2_kit.m.new_block();
    k2_kit.m.call(b_false, k2_kit.writes, vec![use_c_in_false, z0]);
    k2_kit.m.terminate(b_false, Term::CondBr(sel_or, b_or_t, b_or_f));

    let use_c_or_t = k2_kit.m.select(b_or_t, c1, z1, z0);
    k2_kit.m.call(b_or_t, k2_kit.writes, vec![use_c_or_t, z1]);
    k2_kit.m.terminate(b_or_t, Term::Ret);

    let use_c_or_f = k2_kit.m.select(b_or_f, c1, z1, z0);
    let use_t_or_f = k2_kit.m.select(b_or_f, t1, z2, z0);
    k2_kit.m.call(b_or_f, k2_kit.writes, vec![use_c_or_f, use_t_or_f]);
    k2_kit.m.terminate(b_or_f, Term::Ret);

    k2_kit.m.optimise(FACTS | DEAD);
    let sel_cond = |v: V| -> V {
        let V::Inst(id) = v else { unreachable!() };
        match k2_kit.m.insts[id as usize].op {
            Op::Select(cond, ..) => cond,
            _ => panic!("expected select"),
        }
    };
    assert_eq!(sel_cond(use_c_in_true), y_true, "select(c, t, false)==true learns c=true");
    assert_eq!(sel_cond(use_t_in_true), y_true, "select(c, t, false)==true learns t=true");
    assert_eq!(sel_cond(use_c_in_false), c1, "select(c, t, false)==false must not learn c");
    assert_eq!(sel_cond(use_c_or_t), c1, "select(c, true, t)==true must not learn c");
    assert_eq!(sel_cond(use_c_or_f), y_false, "select(c, true, t)==false learns c=false");
    assert_eq!(sel_cond(use_t_or_f), y_false, "select(c, true, t)==false learns t=false");
    k2_kit.m.write();
}

#[test]
fn s4_threads_single_pred_phi_trampoline_and_preserves_invariants() {
    // 1. Safe 1-pred empty trampoline into PHI join threads and rewrites PHI incoming block.
    let mut k = kit();
    let i32t = k.m.int(32);
    let (k0, k1) = (k.m.i32(0), k.m.i32(1));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k0, k1]);
    let cond = k.m.cmp(k.b, pred::IULT, x, y);
    let e = k.m.new_block();
    let other = k.m.new_block();
    let join = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, e, other));
    k.m.terminate(e, Term::Br(join));
    k.m.call(other, k.writes, vec![y, k1]);
    k.m.terminate(other, Term::Br(join));
    let phi = k.m.phi(join, i32t);
    k.m.set_phi(phi, vec![(x, e), (y, other)]);
    k.m.call(join, k.writes, vec![phi, k0]);
    k.m.terminate(join, Term::Ret);

    k.m.optimise(ALL);
    let reached = k.m.reached();
    assert!(!reached[e], "safe 1-pred empty trampoline e into PHI block must thread");
    assert!(reached[k.b] && reached[other] && reached[join]);
    assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, b)) if a == join && b == other));
    let Op::Phi(inc) = &k.m.insts[match phi {
        V::Inst(id) => id as usize,
        _ => unreachable!(),
    }]
    .op
    else {
        panic!("expected phi");
    };
    assert_eq!(inc, &[(x, k.b), (y, other)]);
    k.m.write();

    // 2. Double trampoline `p -> (e1, e2) -> join` threads at most ONE arm so `p` is not duplicated.
    let mut k2 = kit();
    let i32t = k2.m.int(32);
    let (k0, k1) = (k2.m.i32(0), k2.m.i32(1));
    let x = k2.m.call(k2.b, k2.reads, vec![k0, k0]);
    let y = k2.m.call(k2.b, k2.reads, vec![k0, k1]);
    let cond = k2.m.cmp(k2.b, pred::IULT, x, y);
    let (e1, e2, join) = (k2.m.new_block(), k2.m.new_block(), k2.m.new_block());
    k2.m.terminate(k2.b, Term::CondBr(cond, e1, e2));
    k2.m.terminate(e1, Term::Br(join));
    k2.m.terminate(e2, Term::Br(join));
    let phi = k2.m.phi(join, i32t);
    k2.m.set_phi(phi, vec![(x, e1), (y, e2)]);
    k2.m.call(join, k2.writes, vec![phi, k0]);
    k2.m.terminate(join, Term::Ret);

    k2.m.optimise(ALL);
    let r2 = k2.m.reached();
    assert_eq!(
        usize::from(r2[e1]) + usize::from(r2[e2]),
        1,
        "exactly one of the two trampolines must survive to avoid duplicate pred in PHI"
    );
    k2.m.write();

    // 3. Dedicated loop exit into a multi-pred PHI target MUST NOT be threaded.
    let mut k3 = kit();
    let i32t = k3.m.int(32);
    let (k0, k1, k4) = (k3.m.i32(0), k3.m.i32(1), k3.m.i32(4));
    let init_v = k3.m.call(k3.b, k3.reads, vec![k0, k0]);
    let init_c = k3.m.cmp(k3.b, pred::IULT, init_v, k4);
    let h = k3.m.new_block();
    let exit_edge = k3.m.new_block();
    let other_arm = k3.m.new_block();
    let multi_exit = k3.m.new_block();
    k3.m.terminate(k3.b, Term::CondBr(init_c, h, other_arm));
    let iv = k3.m.phi(h, i32t);
    let next = k3.m.bin(h, Bin::Add, iv, k1);
    let cont = k3.m.cmp(h, pred::IULT, next, k4);
    k3.m.terminate(h, Term::CondBr(cont, h, exit_edge));
    k3.m.set_phi(iv, vec![(k0, k3.b), (next, h)]);
    k3.m.terminate(exit_edge, Term::Br(multi_exit));
    k3.m.call(other_arm, k3.writes, vec![init_v, k1]);
    k3.m.terminate(other_arm, Term::Br(multi_exit));
    let exit_phi = k3.m.phi(multi_exit, i32t);
    k3.m.set_phi(exit_phi, vec![(next, exit_edge), (init_v, other_arm)]);
    k3.m.call(multi_exit, k3.writes, vec![exit_phi, k0]);
    k3.m.terminate(multi_exit, Term::Ret);

    k3.m.optimise(ALL);
    let r3 = k3.m.reached();
    assert!(r3[exit_edge], "dedicated loop exit into multi-pred PHI block must be preserved");
    assert!(matches!(k3.m.blocks[h].term, Some(Term::CondBr(_, back, ex)) if back == h && ex == exit_edge));
    k3.m.write();
}

#[test]
fn known_u32_max_and_f32_finiteness_bounds() {
    let mut k = kit();
    let (i1t, i8t, i32t, f32t) = (k.m.int(1), k.m.int(8), k.m.int(32), k.m.float());
    let (k0, k1, k2, k4, k5) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(4), k.m.i32(5));
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k0, k1]);
    let cond = k.m.cmp(k.b, pred::NE, x, k0);

    // DXIL intrinsic helpers for known_u32_max.
    let bin_i32_ty = k.m.func_ty(i32t, vec![i32t, i32t, i32t]);
    k.m.ptr(bin_i32_ty);
    let bin_i32 = k.m.function("dx.op.binary.i32", bin_i32_ty, Some(Attr::ReadNone), false);
    let unary_bits_ty = k.m.func_ty(i32t, vec![i32t, i32t]);
    k.m.ptr(unary_bits_ty);
    let unary_bits =
        k.m.function("dx.op.unaryBits.i32", unary_bits_ty, Some(Attr::ReadNone), false);
    let id0_ty = k.m.func_ty(i32t, vec![i32t]);
    k.m.ptr(id0_ty);
    let flat_tid = k.m.function(
        "dx.op.flattenedThreadIdInGroup.i32",
        id0_ty,
        Some(Attr::ReadNone),
        false,
    );
    let lane_fn = k.m.function("dx.op.waveGetLaneIndex", id0_ty, Some(Attr::ReadOnly), false);
    let tid_ty = k.m.func_ty(i32t, vec![i32t, i32t]);
    k.m.ptr(tid_ty);
    let tid_fn = k.m.function("dx.op.threadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);

    let op96 = k.m.i32(96);
    let op95 = k.m.i32(95);
    let op111 = k.m.i32(111);
    let op31 = k.m.i32(31);
    let op32 = k.m.i32(32);
    let op39 = k.m.i32(39);
    let op40 = k.m.i32(40);
    let bt = k.m.bool(true);

    let v_flat = k.m.call(k.b, flat_tid, vec![op96]);
    let v_tid = k.m.call(k.b, tid_fn, vec![op95, k0]);
    let v_lane = k.m.call(k.b, lane_fn, vec![op111]);
    let v_cnt = k.m.call(k.b, unary_bits, vec![op31, x]);
    let v_fblo = k.m.call(k.b, unary_bits, vec![op32, x]);
    let v_umax = k.m.call(k.b, bin_i32, vec![op39, v_lane, v_cnt]);
    let v_umin = k.m.call(k.b, bin_i32, vec![op40, x, k4]);
    let v_or44 = k.m.bin(k.b, Bin::Or, v_umin, v_umin);
    let v_lshr_dyn = k.m.bin(k.b, Bin::LShr, v_lane, x);
    let v_mul_ok = k.m.bin(k.b, Bin::Mul, v_flat, k4);
    let v_mul_ovf = k.m.bin(k.b, Bin::Mul, x, k4);
    let v_zext_i1 = k.m.cast(k.b, Cast::ZExt, cond, i32t);
    let v_i8_k = k.m.i8(255);
    let v_zext_i8 = k.m.cast(k.b, Cast::ZExt, v_i8_k, i32t);
    let v_urem = k.m.bin(k.b, Bin::URem, x, k5);
    let v_udiv = k.m.bin(k.b, Bin::UDiv, v_flat, k2);
    let v_add_ok = k.m.bin(k.b, Bin::Add, v_lane, v_cnt);

    assert_eq!(k.m.known_u32_max(bt, 8), 1);
    assert_eq!(k.m.known_u32_max(v_i8_k, 8), 255);
    assert_eq!(k.m.known_u32_max(v_zext_i1, 8), 1);
    assert_eq!(k.m.known_u32_max(v_zext_i8, 8), 255);
    assert_eq!(k.m.known_u32_max(v_flat, 8), 1023);
    assert_eq!(k.m.known_u32_max(v_tid, 8), 1023);
    assert_eq!(k.m.known_u32_max(v_lane, 8), 127);
    assert_eq!(k.m.known_u32_max(v_cnt, 8), 32);
    assert_eq!(k.m.known_u32_max(v_fblo, 8), u32::MAX);
    assert_eq!(k.m.known_u32_max(v_umax, 8), 127);
    assert_eq!(k.m.known_u32_max(v_umin, 8), 4);
    // Critical soundness check: max(a)=4, max(b)=4 -> a|b can be 3|4 = 7, NOT 4!
    assert_eq!(k.m.known_u32_max(v_or44, 8), 7);
    assert_eq!(k.m.known_u32_max(v_lshr_dyn, 8), 127);
    assert_eq!(k.m.known_u32_max(v_mul_ok, 8), 1023 * 4);
    assert_eq!(k.m.known_u32_max(v_mul_ovf, 8), u32::MAX);
    assert_eq!(k.m.known_u32_max(v_urem, 8), 4);
    assert_eq!(k.m.known_u32_max(v_udiv, 8), 1023 / 2);
    assert_eq!(k.m.known_u32_max(v_add_ok, 8), 159);
    assert_eq!(k.m.known_u32_max(v_flat, 0), u32::MAX);

    // S5: f32 nonzero-finite & max_abs_f32 / is_provably_finite_f32 checks.
    let unary_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t]);
    k.m.ptr(unary_f32_ty);
    let unary_f32 = k.m.function("dx.op.unary.f32", unary_f32_ty, Some(Attr::ReadNone), false);
    let bin_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t]);
    k.m.ptr(bin_f32_ty);
    let bin_f32 = k.m.function("dx.op.binary.f32", bin_f32_ty, Some(Attr::ReadNone), false);
    let ter_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t, f32t]);
    k.m.ptr(ter_f32_ty);
    let ter_f32 = k.m.function("dx.op.tertiary.f32", ter_f32_ty, Some(Attr::ReadNone), false);

    let f0 = k.m.f32(0.0f32.to_bits());
    let f1 = k.m.f32(1.0f32.to_bits());
    let f1_5 = k.m.f32(1.5f32.to_bits());
    let fn2 = k.m.f32((-2.0f32).to_bits());
    let f_sub = k.m.f32(1);
    let f_huge = k.m.f32(1.0e20f32.to_bits());
    let f_unk = k.m.cast(k.b, Cast::Bitcast, y, f32t);
    let op6 = k.m.i32(6);
    let op7 = k.m.i32(7);
    let op13 = k.m.i32(13);
    let op35 = k.m.i32(35);
    let op36 = k.m.i32(36);
    let op46 = k.m.i32(46);

    let nz_sel_ok = k.m.select(k.b, cond, f1_5, fn2);
    let nz_sel_bad = k.m.select(k.b, cond, f1_5, f0);
    let nz_neg = k.m.bin(k.b, Bin::Sub, f0, f1_5);
    let nz_fabs = k.m.call(k.b, unary_f32, vec![op6, fn2]);
    let nz_fabs_zero = k.m.call(k.b, unary_f32, vec![op6, f0]);

    assert!(k.m.is_provably_nonzero_finite_f32(f1_5));
    assert!(!k.m.is_provably_nonzero_finite_f32(f0));
    assert!(!k.m.is_provably_nonzero_finite_f32(f_sub));
    assert!(k.m.is_provably_nonzero_finite_f32(nz_sel_ok));
    assert!(!k.m.is_provably_nonzero_finite_f32(nz_sel_bad));
    assert!(k.m.is_provably_nonzero_finite_f32(nz_neg));
    assert!(k.m.is_provably_nonzero_finite_f32(nz_fabs));
    assert!(!k.m.is_provably_nonzero_finite_f32(nz_fabs_zero));

    let f_ui = k.m.cast(k.b, Cast::UiToFp, x, f32t);
    let f_sat = k.m.call(k.b, unary_f32, vec![op7, f_unk]);
    let f_sin_ok = k.m.call(k.b, unary_f32, vec![op13, f_sat]);
    let f_sin_bad = k.m.call(k.b, unary_f32, vec![op13, f_unk]);
    let f_add = k.m.bin(k.b, Bin::Add, f_sat, f1_5);
    let f_mul_ok = k.m.bin(k.b, Bin::Mul, f_sat, fn2);
    let f_mul_ovf = k.m.bin(k.b, Bin::Mul, f_huge, f_huge);
    let f_mad_ok = k.m.call(k.b, ter_f32, vec![op46, f_sat, fn2, f1_5]);
    let f_clamp = {
        let lo = k.m.call(k.b, bin_f32, vec![op35, f_unk, f0]);
        k.m.call(k.b, bin_f32, vec![op36, lo, f1])
    };

    // Acyclic diamond PHI vs cyclic loop PHI.
    let b_l = k.m.new_block();
    let b_r = k.m.new_block();
    let b_j = k.m.new_block();
    let b_loop = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, b_l, b_r));
    k.m.terminate(b_l, Term::Br(b_j));
    k.m.terminate(b_r, Term::Br(b_j));
    let phi_acyc = k.m.phi(b_j, f32t);
    k.m.set_phi(phi_acyc, vec![(f_sat, b_l), (f1_5, b_r)]);
    k.m.terminate(b_j, Term::Br(b_loop));
    let phi_cyc = k.m.phi(b_loop, f32t);
    let cyc_next = k.m.bin(b_loop, Bin::Add, phi_cyc, f1);
    k.m.set_phi(phi_cyc, vec![(f0, b_j), (cyc_next, b_loop)]);
    k.m.terminate(b_loop, Term::Ret);

    let _ = (i1t, i8t);
    assert!(k.m.is_provably_finite_f32(f_ui, 6));
    assert!(k.m.is_provably_finite_f32(f_sat, 6));
    assert!(k.m.is_provably_finite_f32(f_sin_ok, 6));
    assert!(!k.m.is_provably_finite_f32(f_sin_bad, 6));
    assert!(k.m.is_provably_finite_f32(f_add, 6));
    assert!(k.m.is_provably_finite_f32(f_mul_ok, 6));
    assert!(!k.m.is_provably_finite_f32(f_mul_ovf, 6), "1e20 * 1e20 exceeds finite bound");
    assert!(k.m.is_provably_finite_f32(f_mad_ok, 6));
    assert!(k.m.is_provably_finite_f32(f_clamp, 6));
    assert!(k.m.is_provably_finite_f32(phi_acyc, 6), "acyclic finite PHI must be finite");
    assert!(!k.m.is_provably_finite_f32(phi_cyc, 6), "cyclic loop PHI must be rejected");
}

#[test]
fn p3c2_wider_mask_narrowing_cse_and_post_clamp_s3c_coalescing() {
    let mut m = Module::default();
    let void = m.void();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i32t = m.int(32);
    let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
    let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let ptr_i8 = m.ptr(i8t);
    let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
    let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);

    let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
    m.ptr(f_bind_ty);
    let f_bind =
        m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);
    let f_heap_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
    m.ptr(f_heap_ty);
    let f_heap =
        m.function("dx.op.createHandleFromHeap", f_heap_ty, Some(Attr::ReadNone), false);
    let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
    m.ptr(f_ann_ty);
    let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);
    let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
    m.ptr(f_load_ty);
    let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);
    let f_store_ty =
        m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
    m.ptr(f_store_ty);
    let f_store =
        m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);
    let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
    m.ptr(f_bin_ty);
    let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

    let b = m.new_block();
    let slot_tbl = m.i32(u32::from(SLOT_TABLES));
    let space = m.i32(ROOT_CBV_SPACE);
    let srv_cls = m.i8(0);
    let uav_cls = m.i8(1);
    let c0 = m.i32(0);
    let c1 = m.i32(1);
    let c4 = m.i32(4);
    let c8 = m.i32(8);
    let c11 = m.i32(11);
    let c12 = m.i32(12);
    let c16 = m.i32(16);
    let c255 = m.i32(255);
    let guard = m.i32(0x7fff_ffc0);
    let bind_tbl = m.aggregate(bind_ty, &[slot_tbl, slot_tbl, space, srv_cls]);
    let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
    let props_srv = m.aggregate(props_ty, &[c11, c0]);
    let b_false = m.bool(false);
    let op_bind = m.i32(217);
    let op_heap = m.i32(218);
    let op_ann = m.i32(216);
    let op_load = m.i32(139);
    let op_store = m.i32(140);
    let op_umin = m.i32(40);
    let undef = m.undef(i32t);
    let mask1 = m.i8(1);
    let mask3 = m.i8(3);
    let mask15 = m.i8(15);

    let h_tbl_raw = m.call(b, f_bind, vec![op_bind, bind_tbl, slot_tbl, b_false]);
    let h_tbl = m.call(b, f_ann, vec![op_ann, h_tbl_raw, props_srv]);
    let h_uav_raw = m.call(b, f_bind, vec![op_bind, bind_uav, c1, b_false]);
    let h_uav = m.call(b, f_ann, vec![op_ann, h_uav_raw, props_srv]);

    // 1. Wider-mask narrowing CSE: mask=15 followed by mask=1 and mask=3 (no status extract).
    let r_wide = m.call(b, f_load, vec![op_load, h_tbl, c0, undef, mask15, c4]);
    let v_w0 = m.extract(b, r_wide, 0);
    let r_n1 = m.call(b, f_load, vec![op_load, h_tbl, c0, undef, mask1, c4]);
    let v_n1 = m.extract(b, r_n1, 0);
    let r_n3 = m.call(b, f_load, vec![op_load, h_tbl, c0, undef, mask3, c4]);
    let v_n3 = m.extract(b, r_n3, 1);
    // Negative: mask=1 WITH status extract (lane 4) must NOT narrow to mask=15!
    let r_status = m.call(b, f_load, vec![op_load, h_tbl, c0, undef, mask1, c4]);
    let v_st0 = m.extract(b, r_status, 0);
    let v_st4 = m.extract(b, r_status, 4);

    // 2. Post-clamp S3c coalescing on SLOT_TABLES (16B-aligned base -> mask=15, align=16).
    let dyn_idx = m.bin(b, Bin::And, v_w0, c255);
    let base16 = m.bin(b, Bin::Shl, dyn_idx, c4);
    let off_4 = m.bin(b, Bin::Add, base16, c4);
    let off_8 = m.bin(b, Bin::Or, base16, c8);
    let off_12 = m.bin(b, Bin::Add, base16, c12);
    let c_l0 = m.call(b, f_load, vec![op_load, h_tbl, base16, undef, mask1, c4]);
    let c_l1 = m.call(b, f_load, vec![op_load, h_tbl, off_4, undef, mask1, c4]);
    let c_l2 = m.call(b, f_load, vec![op_load, h_tbl, off_8, undef, mask1, c4]);
    let c_l3 = m.call(b, f_load, vec![op_load, h_tbl, off_12, undef, mask1, c4]);
    let cv0 = m.extract(b, c_l0, 0);
    let cv1 = m.extract(b, c_l1, 0);
    let cv2 = m.extract(b, c_l2, 0);
    let cv3 = m.extract(b, c_l3, 0);

    // 3a. POSITIVE: Post-clamp S3c coalescing on direct `heap_view_slot()` handle (2 dwords -> mask=3, align=16).
    let heap_slot = m.i32(heap_view_slot());
    let h_heap_raw = m.call(b, f_heap, vec![op_heap, heap_slot, b_false, b_false]);
    let h_heap = m.call(b, f_ann, vec![op_ann, h_heap_raw, props_srv]);
    let hd0 = m.call(b, f_load, vec![op_load, h_heap, base16, undef, mask1, c4]);
    let hd1 = m.call(b, f_load, vec![op_load, h_heap, off_4, undef, mask1, c4]);
    let hdv0 = m.extract(b, hd0, 0);
    let hdv1 = m.extract(b, hd1, 0);

    // 3b. NEGATIVE: `Op::Select(in_heap, heap_slot, dyn_idx)` MUST NOT coalesce
    //     (when `in_heap == false`, `dyn_idx` is an arbitrary title raw SRV whose
    //     byte length is not guaranteed 16B-aligned).
    let in_heap = m.cmp(b, pred::SLT, v_w0, c0);
    let slot_sel = m.select(b, in_heap, heap_slot, dyn_idx);
    let at_sel = m.select(b, in_heap, base16, c0);
    let h_const_raw = m.call(b, f_heap, vec![op_heap, slot_sel, b_false, b_false]);
    let h_const = m.call(b, f_ann, vec![op_ann, h_const_raw, props_srv]);
    let at_p4 = m.bin(b, Bin::Add, at_sel, c4);
    let tc0 = m.call(b, f_load, vec![op_load, h_const, at_sel, undef, mask1, c4]);
    let tc1 = m.call(b, f_load, vec![op_load, h_const, at_p4, undef, mask1, c4]);
    let tcv0 = m.extract(b, tc0, 0);
    let tcv1 = m.extract(b, tc1, 0);

    // 4. NEGATIVE: separately clamped UMin(x, 0x7fff_ffc0) and UMin(x + 4, 0x7fff_ffc0) MUST NOT coalesce!
    let x_plus4 = m.bin(b, Bin::Add, v_st0, c4);
    let cl0 = m.call(b, f_bin, vec![op_umin, v_st0, guard]);
    let cl1 = m.call(b, f_bin, vec![op_umin, x_plus4, guard]);
    let u_l0 = m.call(b, f_load, vec![op_load, h_tbl, cl0, undef, mask1, c4]);
    let u_l1 = m.call(b, f_load, vec![op_load, h_tbl, cl1, undef, mask1, c4]);
    let uv0 = m.extract(b, u_l0, 0);
    let uv1 = m.extract(b, u_l1, 0);

    // 5. NEGATIVE: reverse order in BB (off+4 before off+0) MUST NOT coalesce (dominance safety).
    let c32 = m.i32(32);
    let c36 = m.i32(36);
    let rev1 = m.call(b, f_load, vec![op_load, h_tbl, c36, undef, mask1, c4]);
    let rev0 = m.call(b, f_load, vec![op_load, h_tbl, c32, undef, mask1, c4]);
    let rv1 = m.extract(b, rev1, 0);
    let rv0 = m.extract(b, rev0, 0);

    // 6. NEGATIVE: adjacent SLOT_TABLES loads separated by > 24 body instructions MUST NOT coalesce!
    let c64 = m.i32(64);
    let c68 = m.i32(68);
    let far0 = m.call(b, f_load, vec![op_load, h_tbl, c64, undef, mask1, c4]);
    let fv0 = m.extract(b, far0, 0);
    let mut pad = fv0;
    for step in 0..26u32 {
        let (op, rhs) = if step.is_multiple_of(2) {
            (Bin::Add, v_w0)
        } else {
            (Bin::Xor, v_st0)
        };
        pad = m.bin(b, op, pad, rhs);
    }
    let far1 = m.call(b, f_load, vec![op_load, h_tbl, c68, undef, mask1, c4]);
    let fv1 = m.extract(b, far1, 0);

    // 7. NEGATIVE: UAV narrowing works before store, NOT across store.
    let uav_w = m.call(b, f_load, vec![op_load, h_uav, c0, undef, mask15, c4]);
    let uav_n_before = m.call(b, f_load, vec![op_load, h_uav, c0, undef, mask1, c4]);
    let uav_v0 = m.extract(b, uav_w, 0);
    let uav_v1 = m.extract(b, uav_n_before, 0);
    let mut acc = v_w0;
    for v in [
        v_n1, v_n3, v_st0, v_st4, cv0, cv1, cv2, cv3, hdv0, hdv1, tcv0, tcv1, uv0, uv1, rv0,
        rv1, pad, fv1, uav_v0, uav_v1,
    ] {
        acc = m.bin(b, Bin::Add, acc, v);
    }
    m.call(b, f_store, vec![op_store, h_uav, c16, undef, acc, acc, acc, acc, mask15, c4]);
    let uav_n_after = m.call(b, f_load, vec![op_load, h_uav, c0, undef, mask1, c4]);
    let uav_v2 = m.extract(b, uav_n_after, 0);
    m.call(
        b,
        f_store,
        vec![op_store, h_uav, c0, undef, uav_v2, uav_v2, uav_v2, uav_v2, mask15, c4],
    );
    m.terminate(b, Term::Ret);

    m.optimise(ALL);

    let raw_loads: Vec<(V, V, u8, u32)> = m.blocks[b]
        .body
        .iter()
        .filter_map(|&id| match &m.insts[id as usize].op {
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferLoad.i32" => {
                Some((
                    args[1],
                    args[2],
                    m.int_k(args[4]).unwrap().1 as u8,
                    m.int_k(args[5]).unwrap().1 as u32,
                ))
            }
            _ => None,
        })
        .collect();

    // Expected surviving rawBufferLoad.i32 calls (14 total):
    //  1) h_tbl @ c0 mask=15 (r_wide; r_n1 & r_n3 narrowed into it!)
    //  2) h_tbl @ c0 mask=1  (r_status; kept because lane 4 status is extracted!)
    //  3) h_tbl @ base16 mask=15 align=16 (4 scalar loads coalesced into 1!)
    //  4) h_heap @ base16 mask=3 align=16 (2 direct heap_view_slot scalar loads coalesced!)
    //  5-6) h_const @ at_sel mask=1 AND h_const @ at_p4 mask=1 (Select handle NOT coalesced!)
    //  7-8) h_tbl @ cl0 mask=1 AND h_tbl @ cl1 mask=1 (separately clamped UMin NOT coalesced!)
    //  9-10) h_tbl @ c36 mask=1 AND h_tbl @ c32 mask=1 (reverse order NOT coalesced!)
    // 11-12) h_tbl @ c64 mask=1 AND h_tbl @ c68 mask=1 (distance > 24 NOT coalesced!)
    // 13) h_uav @ c0 mask=15 (uav_n_before narrowed into it!)
    // 14) h_uav @ c0 mask=1  (after store, NOT narrowed across store!)
    assert_eq!(
        raw_loads.len(),
        14,
        "unexpected rawBufferLoad.i32 count: {raw_loads:?}"
    );
    assert!(
        raw_loads.iter().any(|&(h, off, mk, al)| h == h_tbl && off == base16 && mk == 15 && al == 16),
        "4 adjacent SLOT_TABLES scalar loads must coalesce to mask=15, align=16: {raw_loads:?}"
    );
    assert!(
        raw_loads.iter().any(|&(h, off, mk, al)| h == h_heap && off == base16 && mk == 3 && al == 16),
        "2 adjacent direct heap_view_slot scalar loads must coalesce to mask=3, align=16: {raw_loads:?}"
    );
    assert_eq!(
        raw_loads.iter().filter(|&&(h, _, mk, _)| h == h_const && mk == 1).count(),
        2,
        "Select-wrapped heap handle must NOT coalesce: {raw_loads:?}"
    );
    assert_eq!(
        raw_loads.iter().filter(|&&(h, off, _, _)| h == h_tbl && (off == cl0 || off == cl1)).count(),
        2,
        "separately clamped UMin offsets must NOT coalesce: {raw_loads:?}"
    );
    assert_eq!(
        raw_loads.iter().filter(|&&(h, off, mk, _)| h == h_tbl && (off == c64 || off == c68) && mk == 1).count(),
        2,
        "loads separated by > 24 body instructions must NOT coalesce: {raw_loads:?}"
    );
    assert_eq!(
        raw_loads.iter().filter(|&&(h, ..)| h == h_uav).count(),
        2,
        "UAV load before store narrows, load after store stays separate: {raw_loads:?}"
    );
    m.write();
}

#[test]
fn p4_3_select_i1_absorption_and_learn_common_conjunct() {
    // 1. learn(Op::Select) common-conjunct & common-disjunct (FACTS | DEAD only, no FOLD).
    let mut k1 = kit();
    let (z0, z1, z2, z3) = (k1.m.i32(0), k1.m.i32(1), k1.m.i32(2), k1.m.i32(3));
    let (bt, bf) = (k1.m.bool(true), k1.m.bool(false));
    let r0 = k1.m.call(k1.b, k1.reads, vec![z0, z0]);
    let r1 = k1.m.call(k1.b, k1.reads, vec![z0, z1]);
    let r2 = k1.m.call(k1.b, k1.reads, vec![z0, z2]);
    let r3 = k1.m.call(k1.b, k1.reads, vec![z0, z3]);
    let a = k1.m.cmp(k1.b, pred::NE, r0, z0);
    let b = k1.m.cmp(k1.b, pred::NE, r1, z0);
    let c = k1.m.cmp(k1.b, pred::NE, r2, z0);
    let d = k1.m.cmp(k1.b, pred::NE, r3, z0);

    // 1a: select(c, a, and(a, b)) -> holds=true learns a=true (not b/c); holds=false learns nothing.
    let ab_and = k1.m.bin(k1.b, Bin::And, a, b);
    let sel_cc1 = k1.m.select(k1.b, c, a, ab_and);
    let b1_t = k1.m.new_block();
    let b1_f = k1.m.new_block();
    k1.m.terminate(k1.b, Term::CondBr(sel_cc1, b1_t, b1_f));

    let t1_a = k1.m.select(b1_t, a, z1, z0);
    let t1_b = k1.m.select(b1_t, b, z1, z0);
    let t1_c = k1.m.select(b1_t, c, z1, z0);
    k1.m.call(b1_t, k1.writes, vec![t1_a, t1_b]);
    k1.m.call(b1_t, k1.writes, vec![t1_c, z0]);
    k1.m.terminate(b1_t, Term::Ret);

    // 1b: inside b1_f (where a is NOT learned), test select(c, and(a, d), and(b, a)).
    let f1_a = k1.m.select(b1_f, a, z1, z0);
    k1.m.call(b1_f, k1.writes, vec![f1_a, z0]);
    let ad_and = k1.m.bin(b1_f, Bin::And, a, d);
    let ba_and = k1.m.bin(b1_f, Bin::And, b, a);
    let sel_cc2 = k1.m.select(b1_f, c, ad_and, ba_and);
    let b2_t = k1.m.new_block();
    let b2_f = k1.m.new_block();
    k1.m.terminate(b1_f, Term::CondBr(sel_cc2, b2_t, b2_f));

    let t2_a = k1.m.select(b2_t, a, z1, z0);
    let t2_d = k1.m.select(b2_t, d, z1, z0);
    k1.m.call(b2_t, k1.writes, vec![t2_a, t2_d]);
    k1.m.terminate(b2_t, Term::Ret);

    // 1c: inside b2_f, test common disjunct select(c, a, or(a, b)) -> holds=false learns a=false.
    let ab_or = k1.m.bin(b2_f, Bin::Or, a, b);
    let sel_cd1 = k1.m.select(b2_f, c, a, ab_or);
    let b3_t = k1.m.new_block();
    let b3_f = k1.m.new_block();
    k1.m.terminate(b2_f, Term::CondBr(sel_cd1, b3_t, b3_f));

    let t3_a = k1.m.select(b3_t, a, z1, z0);
    k1.m.call(b3_t, k1.writes, vec![t3_a, z0]);
    // 1d: inside b3_t (where a is NOT learned), test select(c, or(d, a), or(a, b)).
    let da_or = k1.m.bin(b3_t, Bin::Or, d, a);
    let sel_cd2 = k1.m.select(b3_t, c, da_or, ab_or);
    let b4_t = k1.m.new_block();
    let b4_f = k1.m.new_block();
    k1.m.terminate(b3_t, Term::CondBr(sel_cd2, b4_t, b4_f));

    k1.m.call(b4_t, k1.writes, vec![z1, z0]);
    k1.m.terminate(b4_t, Term::Ret);

    let f4_a = k1.m.select(b4_f, a, z1, z0);
    let f4_d = k1.m.select(b4_f, d, z1, z0);
    k1.m.call(b4_f, k1.writes, vec![f4_a, f4_d]);
    k1.m.terminate(b4_f, Term::Ret);

    let f3_a = k1.m.select(b3_f, a, z1, z0);
    let f3_b = k1.m.select(b3_f, b, z1, z0);
    k1.m.call(b3_f, k1.writes, vec![f3_a, f3_b]);
    k1.m.terminate(b3_f, Term::Ret);

    k1.m.optimise(FACTS | DEAD);
    let sel_cond = |m: &Module, v: V| -> V {
        let V::Inst(id) = v else { unreachable!() };
        match m.insts[id as usize].op {
            Op::Select(cond, ..) => cond,
            _ => panic!("expected select"),
        }
    };
    assert_eq!(sel_cond(&k1.m, t1_a), bt, "select(c, a, a&b)==true must learn a=true");
    assert_eq!(sel_cond(&k1.m, t1_b), b, "select(c, a, a&b)==true must not learn b");
    assert_eq!(sel_cond(&k1.m, t1_c), c, "select(c, a, a&b)==true must not learn c");
    assert_eq!(sel_cond(&k1.m, f1_a), a, "select(c, a, a&b)==false must not learn a");
    assert_eq!(sel_cond(&k1.m, t2_a), bt, "select(c, a&d, b&a)==true must learn a=true");
    assert_eq!(sel_cond(&k1.m, t2_d), d, "select(c, a&d, b&a)==true must not learn d");
    assert_eq!(sel_cond(&k1.m, t3_a), a, "select(c, a, a|b)==true must not learn a");
    assert_eq!(sel_cond(&k1.m, f3_a), bf, "select(c, a, a|b)==false must learn a=false");
    assert_eq!(sel_cond(&k1.m, f3_b), b, "select(c, a, a|b)==false must not learn b");
    assert_eq!(sel_cond(&k1.m, f4_a), bf, "select(c, d|a, a|b)==false must learn a=false");
    assert_eq!(sel_cond(&k1.m, f4_d), d, "select(c, d|a, a|b)==false must not learn d");
    k1.m.write();

    // 2. Zero-alloc simplify() select i1 rules (FOLD | DEAD, zero new inst allocations).
    let mut k2 = kit();
    let i1t = k2.m.int(1);
    let (q0, q1, q2, q3) = (k2.m.i32(0), k2.m.i32(1), k2.m.i32(2), k2.m.i32(3));
    let (qt, qu) = (k2.m.bool(true), k2.m.undef(i1t));
    let v0 = k2.m.call(k2.b, k2.reads, vec![q0, q0]);
    let v1 = k2.m.call(k2.b, k2.reads, vec![q0, q1]);
    let v2 = k2.m.call(k2.b, k2.reads, vec![q0, q2]);
    let v3 = k2.m.call(k2.b, k2.reads, vec![q0, q3]);
    let sc = k2.m.cmp(k2.b, pred::NE, v0, q0);
    let sa = k2.m.cmp(k2.b, pred::NE, v1, q0);
    let sb = k2.m.cmp(k2.b, pred::NE, v2, q0);
    let sx = k2.m.cmp(k2.b, pred::NE, v3, q0);
    let not_sc = k2.m.bin(k2.b, Bin::Xor, sc, qt);

    let and_cx = k2.m.bin(k2.b, Bin::And, sc, sx);
    let or_cx = k2.m.bin(k2.b, Bin::Or, sc, sx);
    let and_a_notc = k2.m.bin(k2.b, Bin::And, sa, not_sc);
    let or_a_c = k2.m.bin(k2.b, Bin::Or, sa, sc);
    let and_a_c = k2.m.bin(k2.b, Bin::And, sa, sc);

    let s_ccf = k2.m.select(k2.b, sc, sc, sb);
    let s_ctc = k2.m.select(k2.b, sc, sa, sc);
    let s_and_f = k2.m.select(k2.b, sc, sa, and_cx);
    let s_or_t = k2.m.select(k2.b, sc, or_cx, sb);
    let s_peel_t = k2.m.select(k2.b, sc, and_cx, sb);
    let s_peel_f = k2.m.select(k2.b, sc, sa, or_cx);
    let s_id_notc = k2.m.select(k2.b, sc, sa, and_a_notc);
    let s_id_orc = k2.m.select(k2.b, sc, sa, or_a_c);
    let s_id_andc = k2.m.select(k2.b, sc, and_a_c, sa);
    let s_undef_f = k2.m.select(k2.b, sc, sc, qu);
    let s_undef_t = k2.m.select(k2.b, sc, qu, and_cx);

    // Keep `and_a_notc` multi-use so `simplify()` (not `factor_select_i1`) collapses `s_id_notc`.
    let p_multi_notc = k2.m.select(k2.b, and_a_notc, q1, q0);
    let p_id_notc = k2.m.select(k2.b, s_id_notc, q1, q0);
    let p_id_orc = k2.m.select(k2.b, s_id_orc, q1, q0);
    let p_id_andc = k2.m.select(k2.b, s_id_andc, q1, q0);
    for v in [
        s_ccf,
        s_ctc,
        s_and_f,
        s_or_t,
        s_peel_t,
        s_peel_f,
        s_undef_f,
        s_undef_t,
    ] {
        let w = k2.m.select(k2.b, v, q1, q0);
        k2.m.call(k2.b, k2.writes, vec![w, q0]);
    }
    k2.m.call(k2.b, k2.writes, vec![p_multi_notc, p_id_notc]);
    k2.m.call(k2.b, k2.writes, vec![p_id_orc, p_id_andc]);
    k2.m.terminate(k2.b, Term::Ret);

    let insts_before = k2.m.insts.len();
    k2.m.optimise(FOLD | DEAD);
    assert_eq!(k2.m.insts.len(), insts_before, "simplify() must allocate zero instructions");

    fn op_of<'a>(m: &'a Module, v: V) -> &'a Op {
        let V::Inst(id) = v else { panic!("expected inst") };
        &m.insts[id as usize].op
    }
    assert!(matches!(op_of(&k2.m, s_ccf), Op::Bin(Bin::Or, x, y) if *x == sc && *y == sb));
    assert!(matches!(op_of(&k2.m, s_ctc), Op::Bin(Bin::And, x, y) if *x == sc && *y == sa));
    assert!(matches!(op_of(&k2.m, s_and_f), Op::Bin(Bin::And, x, y) if *x == sc && *y == sa));
    assert!(matches!(op_of(&k2.m, s_or_t), Op::Bin(Bin::Or, x, y) if *x == sc && *y == sb));
    assert!(matches!(
        op_of(&k2.m, s_peel_t),
        Op::Select(cc, tt, ff) if *cc == sc && *tt == sx && *ff == sb
    ));
    assert!(matches!(
        op_of(&k2.m, s_peel_f),
        Op::Select(cc, tt, ff) if *cc == sc && *tt == sa && *ff == sx
    ));
    assert_eq!(sel_cond(&k2.m, p_id_notc), sa, "select(c, a, a & !c) must collapse to a");
    assert_eq!(sel_cond(&k2.m, p_id_orc), sa, "select(c, a, a | c) must collapse to a");
    assert_eq!(sel_cond(&k2.m, p_id_andc), sa, "select(c, a & c, a) must collapse to a");
    assert!(
        matches!(op_of(&k2.m, s_undef_f), Op::Select(_, _, ff) if *ff == qu),
        "select(c, c, undef) must not rewrite to or"
    );
    assert!(
        matches!(op_of(&k2.m, s_undef_t), Op::Select(_, tt, _) if *tt == qu),
        "select(c, undef, and(c, x)) must not rewrite to and"
    );
    k2.m.write();

    // 3. factor_select_i1() single-use in-place rewrite + multi-use & dominance guards.
    let mut k3 = kit();
    let (p0, p1, p2, p3) = (k3.m.i32(0), k3.m.i32(1), k3.m.i32(2), k3.m.i32(3));
    let m0 = k3.m.call(k3.b, k3.reads, vec![p0, p0]);
    let m1 = k3.m.call(k3.b, k3.reads, vec![p0, p1]);
    let m2 = k3.m.call(k3.b, k3.reads, vec![p0, p2]);
    let m3 = k3.m.call(k3.b, k3.reads, vec![p0, p3]);
    let fa = k3.m.cmp(k3.b, pred::NE, m0, p0);
    let fb = k3.m.cmp(k3.b, pred::NE, m1, p0);
    let fc_early = k3.m.cmp(k3.b, pred::NE, m2, p0);

    // 3a. Single-use `and(a, b)` with dominating `c_early`: rewrites in place to `and(a, or(c, b))`.
    let u_and = k3.m.bin(k3.b, Bin::And, fa, fb);
    let sel_and = k3.m.select(k3.b, fc_early, fa, u_and);

    // 3b. Multi-use `and(a, b)`: MUST NOT rewrite!
    let u_multi = k3.m.bin(k3.b, Bin::And, fa, fb);
    let sel_multi = k3.m.select(k3.b, fc_early, fa, u_multi);

    // 3c. Single-use `and(a, b)` where `c_late` is defined AFTER `u_late`: MUST NOT rewrite!
    let u_late = k3.m.bin(k3.b, Bin::And, fa, fb);
    let fc_late = k3.m.cmp(k3.b, pred::NE, m3, p0);
    let sel_late = k3.m.select(k3.b, fc_late, fa, u_late);

    let w_u_multi = k3.m.select(k3.b, u_multi, p1, p0);
    let w_sel_multi = k3.m.select(k3.b, sel_multi, p1, p0);
    let w_sel_late = k3.m.select(k3.b, sel_late, p1, p0);
    k3.m.call(k3.b, k3.writes, vec![w_u_multi, w_sel_multi]);
    k3.m.call(k3.b, k3.writes, vec![w_sel_late, p0]);

    let bf_t = k3.m.new_block();
    let bf_f = k3.m.new_block();
    let bf2_t = k3.m.new_block();
    let bf2_f = k3.m.new_block();
    k3.m.terminate(k3.b, Term::CondBr(sel_and, bf_t, bf_f));

    let check_a_t = k3.m.select(bf_t, fa, p1, p0);
    k3.m.call(bf_t, k3.writes, vec![check_a_t, p0]);
    k3.m.terminate(bf_t, Term::Ret);

    // 3d. Dual single-use `or(a, b)` with cross-block dominating `c_early`: rewrites to `or(a, and(c, b))`.
    let u_or = k3.m.bin(bf_f, Bin::Or, fa, fb);
    let sel_or = k3.m.select(bf_f, fc_early, u_or, fa);
    k3.m.terminate(bf_f, Term::CondBr(sel_or, bf2_t, bf2_f));

    k3.m.call(bf2_t, k3.writes, vec![p1, p0]);
    k3.m.terminate(bf2_t, Term::Ret);

    let check_a_f = k3.m.select(bf2_f, fa, p1, p2);
    k3.m.call(bf2_f, k3.writes, vec![check_a_f, p0]);
    k3.m.terminate(bf2_f, Term::Ret);

    let k3_insts_before = k3.m.insts.len();
    k3.m.optimise(FOLD | FACTS | DEAD);
    assert_eq!(k3.m.insts.len(), k3_insts_before, "factor_select_i1 must allocate zero instructions");

    assert!(matches!(op_of(&k3.m, u_and), Op::Bin(Bin::Or, x, y) if *x == fc_early && *y == fb));
    assert!(matches!(op_of(&k3.m, sel_and), Op::Bin(Bin::And, x, y) if *x == fa && *y == u_and));
    assert_eq!(stores(&k3.m, bf_t), [[p1, p0]], "factored And unlocks learn(a=true)");

    assert!(matches!(op_of(&k3.m, u_or), Op::Bin(Bin::And, x, y) if *x == fc_early && *y == fb));
    assert!(matches!(op_of(&k3.m, sel_or), Op::Bin(Bin::Or, x, y) if *x == fa && *y == u_or));
    assert_eq!(stores(&k3.m, bf2_f), [[p2, p0]], "factored Or unlocks learn(a=false)");

    assert!(
        matches!(op_of(&k3.m, u_multi), Op::Bin(Bin::And, x, y) if *x == fa && *y == fb),
        "multi-use and(a, b) must NOT be mutated in place"
    );
    assert!(
        matches!(op_of(&k3.m, sel_multi), Op::Select(cc, tt, ff) if *cc == fc_early && *tt == fa && *ff == u_multi),
        "select of multi-use and(a, b) must remain Select"
    );
    assert!(
        matches!(op_of(&k3.m, u_late), Op::Bin(Bin::And, x, y) if *x == fa && *y == fb),
        "u_late must NOT be mutated when c_late does not dominate it"
    );
    assert!(
        matches!(op_of(&k3.m, sel_late), Op::Select(cc, tt, ff) if *cc == fc_late && *tt == fa && *ff == u_late),
        "select with non-dominating c_late must remain Select"
    );
    k3.m.write();
}

/// The legacy-multiply selects keep their compares for finite factors of unknown
/// sign with every `LARP_HOST_FLOAT` bit: `select(b == 0, 0, a * b)` and
/// `select(a == 0 || b == 0, 0, a * b)` give +0 for `a = -3, b = 0`, the plain
/// product -0.
#[test]
fn legacy_mul_selects_of_signed_finite_factors_stay() {
    struct FloatBitsGuard(Option<u32>);
    impl Drop for FloatBitsGuard {
        fn drop(&mut self) {
            crate::emit::lower::set_test_host_float_bits(self.0);
        }
    }
    let _guard = FloatBitsGuard(crate::emit::lower::set_test_host_float_bits(Some(0)));
    for bits in [0, 2, 7] {
        crate::emit::lower::set_test_host_float_bits(Some(bits));
        let mut k = kit();
        let (i32t, f32t) = (k.m.int(32), k.m.float());
        let (z0, z1) = (k.m.i32(0), k.m.i32(1));
        let a_i = k.m.call(k.b, k.reads, vec![z0, z0]);
        let b_i = k.m.call(k.b, k.reads, vec![z0, z1]);
        // Finite (|x| <= 2^31) and of either sign.
        let a = k.m.cast(k.b, Cast::SiToFp, a_i, f32t);
        let b = k.m.cast(k.b, Cast::SiToFp, b_i, f32t);
        let f0 = k.m.f32(0.0f32.to_bits());
        let m_half = k.m.bin(k.b, Bin::Mul, a, b);
        let b_zero = k.m.cmp(k.b, pred::OEQ, b, f0);
        let half = k.m.select(k.b, b_zero, f0, m_half);
        let m_full = k.m.bin(k.b, Bin::Mul, a, b);
        let a_zero = k.m.cmp(k.b, pred::OEQ, a, f0);
        let b_zero2 = k.m.cmp(k.b, pred::OEQ, b, f0);
        let either = k.m.bin(k.b, Bin::Or, a_zero, b_zero2);
        let full = k.m.select(k.b, either, f0, m_full);
        let out0 = k.m.cast(k.b, Cast::Bitcast, half, i32t);
        let out1 = k.m.cast(k.b, Cast::Bitcast, full, i32t);
        k.m.call(k.b, k.writes, vec![out0, out1]);
        k.m.terminate(k.b, Term::Ret);
        k.m.optimise(ALL);
        let body = &k.m.blocks[k.b].body;
        let count = |f: fn(&Op) -> bool| body.iter().filter(|&&id| f(&k.m.insts[id as usize].op)).count();
        // (the two products and the zero compares of `b` may merge; each select stays)
        assert_eq!(count(|op| matches!(op, Op::Select(..))), 2, "bits={bits}: both selects must stay");
        assert!(count(|op| matches!(op, Op::Cmp(..))) >= 2, "bits={bits}: compares of a and b must stay");
        k.m.write();
    }
}

#[test]
fn p3c3a_rsqrt_fmax_samplecmp_finiteness_and_post_fold_legacy_mul() {
    struct FloatBitsGuard(Option<u32>);
    impl Drop for FloatBitsGuard {
        fn drop(&mut self) {
            crate::emit::lower::set_test_host_float_bits(self.0);
        }
    }
    let _guard = FloatBitsGuard(crate::emit::lower::set_test_host_float_bits(Some(0)));

    // 1. Extended known_u32_max (Phi, Ubfe, Shl+LShr) & f32 finiteness/nonzero bounds.
    let mut k = kit();
    let (i32t, f32t) = (k.m.int(32), k.m.float());
    let (k0, k1, k4, k6, k10, k24, k25, k255) = (
        k.m.i32(0),
        k.m.i32(1),
        k.m.i32(4),
        k.m.i32(6),
        k.m.i32(10),
        k.m.i32(24),
        k.m.i32(25),
        k.m.i32(255),
    );
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);
    let y = k.m.call(k.b, k.reads, vec![k0, k1]);
    let cond = k.m.cmp(k.b, pred::NE, x, k0);

    let ter_i32_ty = k.m.func_ty(i32t, vec![i32t, i32t, i32t, i32t]);
    k.m.ptr(ter_i32_ty);
    let ter_i32 = k.m.function("dx.op.tertiary.i32", ter_i32_ty, Some(Attr::ReadNone), false);
    let op51 = k.m.i32(51);
    let ubfe6 = k.m.call(k.b, ter_i32, vec![op51, k6, k4, x]);
    let ubfe0 = k.m.call(k.b, ter_i32, vec![op51, k0, k4, x]);
    let shl24 = k.m.bin(k.b, Bin::Shl, x, k24);
    let shl_lshr = k.m.bin(k.b, Bin::LShr, shl24, k24);
    assert_eq!(k.m.known_u32_max(ubfe6, 12), 63);
    assert_eq!(k.m.known_u32_max(ubfe0, 12), 0);
    assert_eq!(k.m.known_u32_max(shl_lshr, 12), 255);

    // Acyclic vs cyclic integer PHI in known_u32_max.
    let b_a = k.m.new_block();
    let b_b = k.m.new_block();
    let b_j = k.m.new_block();
    let b_lp = k.m.new_block();
    k.m.terminate(k.b, Term::CondBr(cond, b_a, b_b));
    k.m.terminate(b_a, Term::Br(b_j));
    k.m.terminate(b_b, Term::Br(b_j));
    let iphi_acyc = k.m.phi(b_j, i32t);
    k.m.set_phi(iphi_acyc, vec![(k10, b_a), (k25, b_b)]);
    k.m.terminate(b_j, Term::Br(b_lp));
    let iphi_cyc = k.m.phi(b_lp, i32t);
    let iphi_next = k.m.bin(b_lp, Bin::Add, iphi_cyc, k1);
    k.m.set_phi(iphi_cyc, vec![(k0, b_j), (iphi_next, b_lp)]);
    k.m.terminate(b_lp, Term::Ret);
    assert_eq!(k.m.known_u32_max(iphi_acyc, 12), 25);
    assert_eq!(k.m.known_u32_max(iphi_cyc, 12), u32::MAX);

    // Float bounds: Rsqrt, FDiv, Sqrt, Exp, Log, Dot3, SampleCmp, UiToFp tightening.
    let unary_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t]);
    k.m.ptr(unary_f32_ty);
    let unary_f32 = k.m.function("dx.op.unary.f32", unary_f32_ty, Some(Attr::ReadNone), false);
    let bin_f32_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t]);
    k.m.ptr(bin_f32_ty);
    let bin_f32 = k.m.function("dx.op.binary.f32", bin_f32_ty, Some(Attr::ReadNone), false);
    let dot3_ty = k.m.func_ty(f32t, vec![i32t, f32t, f32t, f32t, f32t, f32t, f32t]);
    k.m.ptr(dot3_ty);
    let dot3_fn = k.m.function("dx.op.dot3.f32", dot3_ty, Some(Attr::ReadNone), false);
    let res_ret_f32 = k.m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
    let scmp_ty = k.m.func_ty(res_ret_f32, vec![i32t, f32t]);
    k.m.ptr(scmp_ty);
    let scmp_fn =
        k.m.function("dx.op.sampleCmpLevelZero.f32", scmp_ty, Some(Attr::ReadOnly), false);

    let f0 = k.m.f32(0.0f32.to_bits());
    let feps = k.m.f32(1e-6f32.to_bits());
    let f1 = k.m.f32(1.0f32.to_bits());
    let f10 = k.m.f32(10.0f32.to_bits());
    let f_unk = k.m.cast(k.b, Cast::Bitcast, x, f32t);
    let f_unk2 = k.m.cast(k.b, Cast::Bitcast, y, f32t);
    let (op7, op21, op23, op24, op25, op35, op36, op55, op65) = (
        k.m.i32(7),
        k.m.i32(21),
        k.m.i32(23),
        k.m.i32(24),
        k.m.i32(25),
        k.m.i32(35),
        k.m.i32(36),
        k.m.i32(55),
        k.m.i32(65),
    );

    let f_sat = k.m.call(k.b, unary_f32, vec![op7, f_unk]);
    let f_fmax_eps = k.m.call(k.b, bin_f32, vec![op35, f_unk, feps]);
    let f_fmax_zero = k.m.call(k.b, bin_f32, vec![op35, f_unk, f0]);
    let f_clamp_pos = k.m.call(k.b, bin_f32, vec![op36, f_fmax_eps, f1]);
    let f_rsqrt_ok = k.m.call(k.b, unary_f32, vec![op25, f_fmax_eps]);
    let f_rsqrt_bad = k.m.call(k.b, unary_f32, vec![op25, f_fmax_zero]);
    let f_div_ok = k.m.bin(k.b, Bin::SDiv, f_sat, f_fmax_eps);
    let f_sqrt_ok = k.m.call(k.b, unary_f32, vec![op24, f_clamp_pos]);
    let f_sqrt_bad = k.m.call(k.b, unary_f32, vec![op24, f_unk]);
    let f_fmin10 = k.m.call(k.b, bin_f32, vec![op36, f_unk, f10]);
    let f_exp_ok = k.m.call(k.b, unary_f32, vec![op21, f_fmin10]);
    let f_exp_bad = k.m.call(k.b, unary_f32, vec![op21, f_unk]);
    let f_log_ok = k.m.call(k.b, unary_f32, vec![op23, f_clamp_pos]);
    let f_dot3 = k.m.call(k.b, dot3_fn, vec![op55, f_sat, f_sat, f_sat, f1, f1, f1]);
    let scmp_ret = k.m.call(k.b, scmp_fn, vec![op65, f_unk]);
    let f_scmp = k.m.extract(k.b, scmp_ret, 0);
    let f_one_plus_sat = k.m.bin(k.b, Bin::Add, f1, f_sat);
    let u8_v = k.m.bin(k.b, Bin::And, x, k255);
    let f_ui_tight = k.m.cast(k.b, Cast::UiToFp, u8_v, f32t);

    assert!(k.m.is_provably_finite_f32(f_rsqrt_ok, 6));
    assert!(!k.m.is_provably_finite_f32(f_rsqrt_bad, 6));
    assert!(k.m.is_provably_finite_f32(f_div_ok, 6));
    assert!(k.m.is_provably_finite_f32(f_sqrt_ok, 6));
    assert!(!k.m.is_provably_finite_f32(f_sqrt_bad, 6));
    assert!(k.m.is_provably_finite_f32(f_exp_ok, 6));
    assert!(!k.m.is_provably_finite_f32(f_exp_bad, 6));
    assert!(k.m.is_provably_finite_f32(f_log_ok, 6));
    assert!(k.m.is_provably_finite_f32(f_dot3, 6));
    assert!(k.m.is_provably_finite_f32(f_scmp, 6));
    assert_eq!(k.m.max_abs_f32(f_ui_tight, 4, &mut Vec::new()), Some(255.0));
    assert!(k.m.is_provably_nonzero_finite_f32(f_clamp_pos));
    assert!(k.m.is_provably_nonzero_finite_f32(f_one_plus_sat));
    assert!(
        !k.m.is_provably_nonzero_finite_f32(f_fmax_eps),
        "unbounded FMax(x, eps) can be +Inf and must not be nonzero-finite"
    );

    // 2. Post-fold legacy_mul cleanup in opt.rs simplify():
    let build_legacy_mul_case = |bits: u32| -> (Module, usize, usize) {
        crate::emit::lower::set_test_host_float_bits(Some(bits));
        let mut k2 = kit();
        let (i32t, f32t) = (k2.m.int(32), k2.m.float());
        let (z0, z1) = (k2.m.i32(0), k2.m.i32(1));
        let a_i = k2.m.call(k2.b, k2.reads, vec![z0, z0]);
        let b_i = k2.m.call(k2.b, k2.reads, vec![z0, z1]);
        let fa = k2.m.cast(k2.b, Cast::Bitcast, a_i, f32t);
        let fb = k2.m.cast(k2.b, Cast::Bitcast, b_i, f32t);

        let unary_f32_ty = k2.m.func_ty(f32t, vec![i32t, f32t]);
        k2.m.ptr(unary_f32_ty);
        let unary_f32 =
            k2.m.function("dx.op.unary.f32", unary_f32_ty, Some(Attr::ReadNone), false);
        let bin_f32_ty = k2.m.func_ty(f32t, vec![i32t, f32t, f32t]);
        k2.m.ptr(bin_f32_ty);
        let bin_f32 =
            k2.m.function("dx.op.binary.f32", bin_f32_ty, Some(Attr::ReadNone), false);
        let res_ret_f32 =
            k2.m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let scmp_ty = k2.m.func_ty(res_ret_f32, vec![i32t, f32t]);
        k2.m.ptr(scmp_ty);
        let scmp_fn = k2.m.function(
            "dx.op.sampleCmpLevelZero.f32",
            scmp_ty,
            Some(Attr::ReadOnly),
            false,
        );

        let f0 = k2.m.f32(0.0f32.to_bits());
        let feps = k2.m.f32(1e-6f32.to_bits());
        let f1 = k2.m.f32(1.0f32.to_bits());
        let (op25, op35, op36, op65) =
            (k2.m.i32(25), k2.m.i32(35), k2.m.i32(36), k2.m.i32(65));

        // Half-finite legacy_mul with provably nonzero-finite factor `clamp(fa, 1e-6, 1.0)`:
        let cl_lo = k2.m.call(k2.b, bin_f32, vec![op35, fa, feps]);
        let cl = k2.m.call(k2.b, bin_f32, vec![op36, cl_lo, f1]);
        let m_half = k2.m.bin(k2.b, Bin::Mul, cl, fb);
        let c_half = k2.m.cmp(k2.b, pred::OEQ, cl, f0);
        let sel_half = k2.m.select(k2.b, c_half, f0, m_half);

        // Full legacy_mul with `rsqrt(FMax(fa, 1e-6))` * `sampleCmp`: both finite!
        let rsq = k2.m.call(k2.b, unary_f32, vec![op25, cl_lo]);
        let scmp_r = k2.m.call(k2.b, scmp_fn, vec![op65, fb]);
        let scmp = k2.m.extract(k2.b, scmp_r, 0);
        let m_full = k2.m.bin(k2.b, Bin::Mul, rsq, scmp);
        let c_a = k2.m.cmp(k2.b, pred::OEQ, rsq, f0);
        let c_b = k2.m.cmp(k2.b, pred::OEQ, scmp, f0);
        let c_or = k2.m.bin(k2.b, Bin::Or, c_a, c_b);
        let sel_full = k2.m.select(k2.b, c_or, f0, m_full);

        let out0 = k2.m.cast(k2.b, Cast::Bitcast, sel_half, i32t);
        let out1 = k2.m.cast(k2.b, Cast::Bitcast, sel_full, i32t);
        k2.m.call(k2.b, k2.writes, vec![out0, out1]);
        k2.m.terminate(k2.b, Term::Ret);
        k2.m.optimise(ALL);
        let selects = k2.m.blocks[k2.b]
            .body
            .iter()
            .filter(|&&id| matches!(k2.m.insts[id as usize].op, Op::Select(..)))
            .count();
        let cmps = k2.m.blocks[k2.b]
            .body
            .iter()
            .filter(|&&id| matches!(k2.m.insts[id as usize].op, Op::Cmp(..)))
            .count();
        k2.m.write();
        (k2.m, selects, cmps)
    };

    // At bits=0: half-finite nonzero-finite folds unconditionally (0 selects for it),
    // while finite*finite (rsqrt * sampleCmp) keeps its 1 select + 2 cmps.
    let (_, sel0, cmp0) = build_legacy_mul_case(0);
    assert_eq!(sel0, 1, "at bits=0, nonzero-finite half-finite folds, finite*finite stays guarded");
    assert_eq!(cmp0, 2);

    // At bits=2 the same: finite factors of unknown sign keep both compares, as
    // `-3 * 0` would be -0 where the select gives +0.
    let (_, sel2, cmp2) = build_legacy_mul_case(2);
    assert_eq!(sel2, 1, "at bits=2, finite*finite of unknown sign must stay guarded");
    assert_eq!(cmp2, 2);
    let _ = f_unk2;
}

#[test]
fn licm_hoists_invariant_host_table_handle_chain_and_keeps_variant_and_lanes_in_loop() {
    let mut m = Module::default();
    let void = m.void();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i32t = m.int(32);
    let ptr_i8 = m.ptr(i8t);
    let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
    let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
    let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let ret4_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);

    let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(tid_ty);
    let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);
    let binding_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
    m.ptr(binding_ty);
    let binding_fn = m.function("dx.op.createHandleFromBinding", binding_ty, Some(Attr::ReadNone), false);
    let heap_ty = m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
    m.ptr(heap_ty);
    let heap_fn = m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
    let annotate_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
    m.ptr(annotate_ty);
    let annotate_fn = m.function("dx.op.annotateHandle", annotate_ty, Some(Attr::ReadNone), false);
    let raw_load_ty = m.func_ty(ret4_ty, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
    m.ptr(raw_load_ty);
    let raw_load_fn = m.function("dx.op.rawBufferLoad.i32", raw_load_ty, Some(Attr::ReadOnly), false);
    let wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(wave_ty);
    let wave_fn = m.function("dx.op.waveReadLaneFirst.i32", wave_ty, Some(Attr::NoUnwind), false);
    let sink_ty = m.func_ty(void, vec![i32t, handle_ty, i32t]);
    m.ptr(sink_ty);
    let sink_fn = m.function("dx.op.rawBufferStore.i32", sink_ty, Some(Attr::NoUnwind), false);

    // Preheader -> Header -> Exit (with Header -> Header back-edge).
    let preheader = m.new_block();
    let header = m.new_block();
    let exit = m.new_block();

    let k0 = m.i32(0);
    let k1 = m.i32(1);
    let k4 = m.i32(4);
    let k16 = m.i32(16);
    let mask1 = m.i8(1);
    let no = m.bool(false);

    // Preheader defines loop-invariant inputs.
    let tid = m.call(preheader, tid_fn, vec![k0, k0]);
    m.terminate(preheader, Term::Br(header));

    // Loop induction phi in header.
    let phi = m.phi(header, i32t);

    // Loop-invariant SLOT_TABLES descriptor-handle chain emitted inside the loop:
    let slot_t = m.i32(u32::from(SLOT_TABLES));
    let space = m.i32(ROOT_CBV_SPACE);
    let srv_cls = m.i8(0);
    let bind_c = m.aggregate(bind_ty, &[slot_t, slot_t, space, srv_cls]);
    let props_c = m.aggregate(props_ty, &[k0, k0]);
    let op_bind = m.i32(217);
    let op_ann = m.i32(216);
    let op_load = m.i32(139);
    let op_heap = m.i32(218);
    let op_wave = m.i32(118);
    let op_store = m.i32(140);
    let tbl_raw = m.call(header, binding_fn, vec![op_bind, bind_c, slot_t, no]);
    let tbl_h = m.call(header, annotate_fn, vec![op_ann, tbl_raw, props_c]);
    let tbl_off = m.bin(header, Bin::Shl, tid, k4);
    let tbl_ret = m.call(header, raw_load_fn, vec![op_load, tbl_h, tbl_off, k0, mask1, k4]);
    let slot_idx = m.extract(header, tbl_ret, 0);
    let res_raw = m.call(header, heap_fn, vec![op_heap, slot_idx, no, no]);
    let res_h = m.call(header, annotate_fn, vec![op_ann, res_raw, props_c]);

    // Wave op (Effect::Lanes) MUST stay inside the loop even though its operand is invariant!
    let lane_val = m.call(header, wave_fn, vec![op_wave, tid]);
    // Loop-variant add & store MUST stay inside the loop!
    let next = m.bin(header, Bin::Add, phi, k1);
    let sum = m.bin(header, Bin::Add, next, lane_val);
    m.call(header, sink_fn, vec![op_store, res_h, sum]);
    let cond = m.cmp(header, pred::IULT, next, k16);
    m.terminate(header, Term::CondBr(cond, header, exit));
    m.set_phi(phi, vec![(k0, preheader), (next, header)]);
    m.terminate(exit, Term::Ret);

    m.optimise(ALL);

    let in_preheader = |v: V| matches!(v, V::Inst(id) if m.blocks[preheader].body.contains(&id));
    let in_header = |v: V| matches!(v, V::Inst(id) if m.blocks[header].body.contains(&id));

    // Entire loop-invariant SLOT_TABLES load + heap handle creation chain must hoist to preheader.
    assert!(in_preheader(tbl_ret), "SLOT_TABLES rawBufferLoad must hoist to preheader");
    assert!(in_preheader(res_raw), "createHandleFromHeap must hoist to preheader");
    assert!(in_preheader(res_h), "annotateHandle must hoist to preheader");

    // Wave op (Effect::Lanes) and loop-variant induction math must remain in header.
    assert!(in_header(lane_val), "wave op (Effect::Lanes) must stay in loop header");
    assert!(in_header(next), "loop-variant increment must stay in loop header");
    m.write();
}

#[test]
fn simplify_folds_integer_constant_chains_and_pow2_mul() {
    let mut k = kit();
    let (k0, k2, k3, k4, k12, k16, kff, kf0) = (
        k.m.i32(0),
        k.m.i32(2),
        k.m.i32(3),
        k.m.i32(4),
        k.m.i32(12),
        k.m.i32(16),
        k.m.i32(0xff),
        k.m.i32(0xf0),
    );
    let x = k.m.call(k.b, k.reads, vec![k0, k0]);

    let add_chain = {
        let a = k.m.bin(k.b, Bin::Add, x, k4);
        k.m.bin(k.b, Bin::Add, a, k12)
    };
    let sub_cancel = k.m.bin(k.b, Bin::Sub, x, x);
    let mul_pow2 = k.m.bin(k.b, Bin::Mul, x, k16);
    let and_chain = {
        let a = k.m.bin(k.b, Bin::And, x, kff);
        k.m.bin(k.b, Bin::And, a, kf0)
    };
    let shl_chain = {
        let a = k.m.bin(k.b, Bin::Shl, x, k2);
        k.m.bin(k.b, Bin::Shl, a, k3)
    };
    k.m.call(k.b, k.writes, vec![add_chain, sub_cancel]);
    k.m.call(k.b, k.writes, vec![mul_pow2, and_chain]);
    k.m.call(k.b, k.writes, vec![shl_chain, k0]);
    k.m.terminate(k.b, Term::Ret);

    k.m.optimise(FOLD | DEAD);

    let inst_op = |v: V| -> &Op {
        let V::Inst(id) = v else { panic!("expected inst") };
        &k.m.insts[id as usize].op
    };
    assert!(
        matches!(inst_op(add_chain), Op::Bin(Bin::Add, a, c) if *a == x && k.m.int_k(*c) == Some((32, 16))),
        "(x + 4) + 12 must fold to x + 16"
    );
    assert_eq!(stores(&k.m, k.b)[0][1], k0, "x - x must fold to 0");
    assert!(
        matches!(inst_op(mul_pow2), Op::Bin(Bin::Shl, a, c) if *a == x && k.m.int_k(*c) == Some((32, 4))),
        "x * 16 must strength-reduce to x << 4"
    );
    assert!(
        matches!(inst_op(and_chain), Op::Bin(Bin::And, a, c) if *a == x && k.m.int_k(*c) == Some((32, 0xf0))),
        "(x & 0xff) & 0xf0 must fold to x & 0xf0"
    );
    assert!(
        matches!(inst_op(shl_chain), Op::Bin(Bin::Shl, a, c) if *a == x && k.m.int_k(*c) == Some((32, 5))),
        "(x << 2) << 3 must fold to x << 5"
    );
    k.m.write();
}

#[test]
fn upgrade_raw_alignments_and_coalesce_raw_stores() {
    let mut m = Module::default();
    let void = m.void();
    let i1t = m.int(1);
    let i8t = m.int(8);
    let i32t = m.int(32);
    let ptr_i8 = m.ptr(i8t);
    let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
    let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
    let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
    let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

    let main_ty = m.func_ty(void, vec![]);
    m.ptr(main_ty);
    m.function("main", main_ty, None, true);

    let binding_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
    m.ptr(binding_ty);
    let binding_fn = m.function("dx.op.createHandleFromBinding", binding_ty, Some(Attr::ReadNone), false);
    let annotate_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
    m.ptr(annotate_ty);
    let annotate_fn = m.function("dx.op.annotateHandle", annotate_ty, Some(Attr::ReadNone), false);
    let raw_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
    m.ptr(raw_load_ty);
    let raw_load_fn = m.function("dx.op.rawBufferLoad.i32", raw_load_ty, Some(Attr::ReadOnly), false);
    let raw_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
    m.ptr(raw_store_ty);
    let raw_store_fn = m.function("dx.op.rawBufferStore.i32", raw_store_ty, Some(Attr::NoUnwind), false);
    let tid_ty = m.func_ty(i32t, vec![i32t, i32t]);
    m.ptr(tid_ty);
    let tid_fn = m.function("dx.op.threadId.i32", tid_ty, Some(Attr::ReadNone), false);

    let b = m.new_block();
    let (k0, k4, k8, k12, k16) = (m.i32(0), m.i32(4), m.i32(8), m.i32(12), m.i32(16));
    let iu = m.undef(i32t);
    let no = m.bool(false);
    let mask1 = m.i8(1);
    let mask15 = m.i8(15);

    let slot_mem = m.i32(u32::from(SLOT_MEMORY));
    let space = m.i32(ROOT_CBV_SPACE);
    let srv_cls = m.i8(0);
    let bind_c = m.aggregate(bind_ty, &[slot_mem, slot_mem, space, srv_cls]);
    let props_c = m.aggregate(props_ty, &[k0, k0]);
    let (op_bind, op_ann, op_tid, op_load, op_store, kff) =
        (m.i32(217), m.i32(216), m.i32(93), m.i32(139), m.i32(140), m.i32(0xff));
    let raw_h = m.call(b, binding_fn, vec![op_bind, bind_c, slot_mem, no]);
    let mem_h = m.call(b, annotate_fn, vec![op_ann, raw_h, props_c]);

    // Bounded 16-byte aligned base offset: (tid & 0xFF) << 4.
    let tid = m.call(b, tid_fn, vec![op_tid, k0]);
    let clamped = m.bin(b, Bin::And, tid, kff);
    let base = m.bin(b, Bin::Shl, clamped, k4);

    // 1. Multi-dword load emitted with align=4 must upgrade to align=16.
    let loaded = m.call(b, raw_load_fn, vec![op_load, mem_h, base, iu, mask15, k4]);
    let v0 = m.extract(b, loaded, 0);
    let v1 = m.extract(b, loaded, 1);
    let v2 = m.extract(b, loaded, 2);
    let v3 = m.extract(b, loaded, 3);

    // 2. Four adjacent scalar stores to [base+16, +20, +24, +28] must coalesce
    //    into one mask=15, align=16 store.
    let off0 = m.bin(b, Bin::Add, base, k16);
    let off1 = m.bin(b, Bin::Add, off0, k4);
    let off2 = m.bin(b, Bin::Add, off0, k8);
    let off3 = m.bin(b, Bin::Add, off0, k12);
    m.call(b, raw_store_fn, vec![op_store, mem_h, off0, iu, v0, iu, iu, iu, mask1, k4]);
    m.call(b, raw_store_fn, vec![op_store, mem_h, off1, iu, v1, iu, iu, iu, mask1, k4]);
    m.call(b, raw_store_fn, vec![op_store, mem_h, off2, iu, v2, iu, iu, iu, mask1, k4]);
    m.call(b, raw_store_fn, vec![op_store, mem_h, off3, iu, v3, iu, iu, iu, mask1, k4]);
    m.terminate(b, Term::Ret);

    m.optimise(ALL);

    // Check load alignment upgraded to 16.
    let load_align = m.blocks[b]
        .body
        .iter()
        .find_map(|&id| match &m.insts[id as usize].op {
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferLoad.i32" => {
                m.int_k(args[5]).map(|(_, a)| a)
            }
            _ => None,
        });
    assert_eq!(load_align, Some(16), "16-byte aligned rawBufferLoad(mask=15) must upgrade align to 16");

    // Check 4 scalar stores coalesced into 1 mask=15, align=16 store.
    let store_calls: Vec<(Option<u64>, Option<u64>)> = m.blocks[b]
        .body
        .iter()
        .filter_map(|&id| match &m.insts[id as usize].op {
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferStore.i32" => {
                Some((m.int_k(args[8]).map(|(_, x)| x), m.int_k(args[9]).map(|(_, x)| x)))
            }
            _ => None,
        })
        .collect();
    assert_eq!(store_calls, vec![(Some(15), Some(16))], "4 adjacent scalar stores must coalesce into mask=15, align=16");
    m.write();
}

#[test]
fn fold_keeps_equal_heap_index_phis_apart_by_kind() {
    let run = |flags: [bool; 2]| -> (V, V, V) {
        let mut k = kit();
        let i32t = k.m.int(32);
        let i1t = k.m.int(1);
        let i8t = k.m.int(8);
        let ptr_i8 = k.m.ptr(i8t);
        let handle_ty = k.m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let heap_ty = k.m.func_ty(handle_ty, vec![i32t, i32t, i1t, i1t]);
        let heap = k.m.function("dx.op.createHandleFromHeap", heap_ty, Some(Attr::ReadNone), false);
        let (op_heap, yes, no) = (k.m.i32(218), k.m.bool(true), k.m.bool(false));
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![one, one]);
        let y = k.m.call(k.b, k.reads, vec![two, two]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let (then, other, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(cond, then, other));
        k.m.terminate(then, Term::Br(join));
        k.m.terminate(other, Term::Br(join));

        let first = k.m.phi(join, i32t);
        k.m.set_phi(first, vec![(x, then), (x, other)]);
        let second = k.m.phi(join, i32t);
        k.m.set_phi(second, vec![(x, then), (x, other)]);

        let flag = |non_uniform| if non_uniform { yes } else { no };
        let first_h = k.m.call(join, heap, vec![op_heap, first, no, flag(flags[0])]);
        let second_h = k.m.call(join, heap, vec![op_heap, second, no, flag(flags[1])]);
        let void_ty = k.m.void();
        let sink_ty = k.m.func_ty(void_ty, vec![handle_ty, i32t]);
        let sink = k.m.function("dx.op.useHandle", sink_ty, Some(Attr::NoUnwind), false);
        k.m.call(join, sink, vec![first_h, one]);
        k.m.call(join, sink, vec![second_h, two]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(FOLD);

        let index = |m: &Module, handle: V| {
            let V::Inst(i) = handle else { panic!() };
            let Op::Call(_, args) = &m.insts[i as usize].op else { panic!() };
            args[1]
        };
        (index(&k.m, first_h), index(&k.m, second_h), x)
    };

    for flags in [[false, true], [true, false]] {
        let (a, b, x) = run(flags);
        assert_ne!(a, b, "flags {flags:?}");
        assert_ne!(a == x, b == x, "exactly one mixed-kind phi should fold: {flags:?}");
    }
    for flags in [[false, false], [true, true]] {
        let (a, b, x) = run(flags);
        assert_eq!(a, b, "flags {flags:?}");
        assert_eq!(a, x, "same-kind phis should fold to their common input: {flags:?}");
    }
}
