//! Miss ray-ID read guard (`LARP_RAY_ID_READS`).
//!
//! For listed shaders where a 2D texture read consumes results written only for
//! rays that hit, screens the read against the corresponding ray-ID texture
//! holding `miss` (`0xFFFFFFFF`).

use super::{Attr, Fields, Inst, Lower, V, Why, pred};

pub(crate) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_ON.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on_default_true("LARP_RAY_ID_READS"))
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_ON: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

const TEXTURE_LOAD: u32 = 66;
const TEXTURE_2D: (u32, u32) = (2, 0x409);

impl Lower<'_> {
    pub(super) fn ray_written(
        &mut self,
        inst: &Inst,
        kind: u32,
        uav: bool,
        coords: &[V],
    ) -> Result<Option<V>, Why> {
        let Some(entry) = super::super::by_hash::ray_id_reads() else {
            return Ok(None);
        };
        if !entry.reads.contains(&inst.machine.offset) {
            return Ok(None);
        }
        if inst.name() != "image_load" || kind != TEXTURE_2D.0 || uav {
            return Err("a screened read that is not a 2D texture load");
        }
        let p = self.x.p;
        let site = (0..p.blocks.len())
            .find_map(|b| {
                p.blocks[b]
                    .insts
                    .iter()
                    .position(|i| i.machine.offset == entry.id_read)
                    .map(|i| (b, i))
            })
            .ok_or("the ray-ID read of a screened read")?;
        let Fields::Image { dim: 1, .. } = p.blocks[site.0].insts[site.1].fields else {
            return Err("a ray-ID read that is not a 2D image read");
        };
        let src = self
            .descriptors
            .get(&(site, false))
            .copied()
            .ok_or("an untracked ray-ID view")?;
        let h = self.handle(site, src, false, TEXTURE_2D)?;
        let c = self.cur;
        let iu = self.s.m.undef(self.s.t.i32);
        let level = self.s.m.i32(0);
        let r = self.s.op(
            c,
            "textureLoad.f32",
            Attr::ReadOnly,
            self.s.t.res_ret,
            TEXTURE_LOAD,
            &[h, level, coords[0], coords[1], iu, iu, iu, iu],
        );
        let id = self.s.m.extract(c, r, 0);
        let id = self.as_int(id);
        let miss = self.s.m.i32(entry.miss);
        Ok(Some(self.s.m.cmp(c, pred::NE, id, miss)))
    }
}
