//! Automatic fallback to original shader translations when the host driver
//! refuses a pipeline containing a replacement shader, plus mesh-output pruning
//! when a mesh+pixel pipeline exceeds the 32 KiB D3D12 mesh output limit.

use std::sync::{Arc, OnceLock};

use larp_shader::emit::HostShader;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_INVALID_CALL, DXGI_ERROR_UNSUPPORTED};

use super::host::{GraphicsState, HostPipeline, Refusal};
use super::{Shader, Translated};

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on_default_true("LARP_SHADER_REPLACE_RETRY"))
}

impl Shader {
    /// Retains the untransformed translation before a replacement shader
    /// overwrites `dxil`, so pipeline creation can retry with it if the host
    /// driver refuses the replacement.
    pub(super) fn keep_original(&self, source: &Translated, host: HostShader) {
        let translated = Translated {
            host,
            used: source.used.clone(),
            stores: source.stores,
            stores_by_address: source.stores_by_address,
            stores_images: source.stores_images,
            threads: source.threads,
            replaced: false,
        };
        let _ = self.original.set(Arc::new(Self {
            stage: self.stage,
            hash: self.hash.clone(),
            container: self.container.clone(),
            translated: OnceLock::from(Some(translated)),
            original: OnceLock::new(),
            quad: OnceLock::new(),
        }));
    }
}

fn should_retry(refusal: &Refusal, shaders: &[Arc<Shader>]) -> bool {
    if !enabled() || !shaders.iter().any(|s| s.original.get().is_some()) {
        return false;
    }
    let Refusal::Host { what, error } = refusal;
    matches!(
        error.code(),
        E_FAIL | E_INVALIDARG | DXGI_ERROR_INVALID_CALL | DXGI_ERROR_UNSUPPORTED
    ) && (*what == "root signature" || !super::guard::stopped())
}

impl HostPipeline {
    /// Creates a host pipeline under [`super::shader_gate::scope`], retrying
    /// once with original translations if a replacement shader caused a driver
    /// refusal.
    pub(in crate::pipeline) fn with_replacements(
        shaders: &[Arc<Shader>],
        graphics: Option<&GraphicsState>,
        quad: bool,
    ) -> Option<Self> {
        let _scope = super::shader_gate::scope(shaders);
        super::host::clear_refusal();
        let first = Self::new(shaders, graphics, quad);
        if first.is_some() {
            return first;
        }
        let refusal = super::host::take_refusal()?;
        if !should_retry(&refusal, shaders) {
            return None;
        }
        let originals: Vec<_> = shaders
            .iter()
            .map(|s| s.original.get().unwrap_or(s).clone())
            .collect();
        let Refusal::Host { what, error } = &refusal;
        tracing::warn!(
            ?shaders,
            %what,
            %error,
            "retrying a refused pipeline with its original shader translations"
        );
        super::host::clear_refusal();
        let mut pipeline = Self::new(&originals, graphics, quad)?;
        for stage in &mut pipeline.stages {
            if stage.heap_structures && !stage.translated().replaced {
                stage.heap_structures = false;
            }
        }
        Some(pipeline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_gate_skips_when_no_originals_exist() {
        let refusal = Refusal::Host {
            what: "compute pipeline",
            error: windows::core::Error::from(E_INVALIDARG),
        };
        assert!(!should_retry(&refusal, &[]));
    }
}
