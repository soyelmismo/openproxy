use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    Acquired, ContractError, ContractLimits, ContractTransport, SourceDescriptor, TransportCache,
};
use crate::client_contract::refresh::{AcquiredSource, ConditionalFetch, fetch_conditional};

/// Infraestructura compartida de un driver de release: el transporte, la cache
/// y los límites del base.
///
/// [`super::CodexReleaseDriver`] y
/// [`super::super::codebuddy_runtime::CodeBuddyReleaseDriver`] llevan el mismo
/// trío de estado y fabrican motores de adquisición nuevos por ronda: el
/// contador de bytes frescos es propiedad de la ronda, no del driver.
pub(crate) struct ReleaseInfra {
    transport: Arc<dyn ContractTransport>,
    cache: Arc<TransportCache>,
    limits: ContractLimits,
}

impl ReleaseInfra {
    /// Construye la infraestructura compartida.
    pub(crate) fn new(
        transport: Arc<dyn ContractTransport>,
        cache: Arc<TransportCache>,
        limits: ContractLimits,
    ) -> Self {
        Self {
            transport,
            cache,
            limits,
        }
    }

    /// La cache compartida, para inspección o precalentamiento.
    pub(crate) fn cache(&self) -> &Arc<TransportCache> {
        &self.cache
    }

    /// Los límites de la ronda.
    pub(crate) fn limits(&self) -> &ContractLimits {
        &self.limits
    }

    /// Un motor de adquisición nuevo sobre la misma infraestructura: su
    /// contador de bytes frescos arranca en cero para cada ronda.
    pub(crate) fn acquirer_core(&self) -> AcquirerCore {
        AcquirerCore::new(
            Arc::clone(&self.transport),
            Arc::clone(&self.cache),
            self.limits,
        )
    }
}

/// Motor compartido de adquisición condicional sobre la infraestructura del
/// base.
///
/// Delega la máquina de estados HTTP condicional en [`fetch_conditional`] y
/// lleva únicamente el contador de bytes frescos por ronda.
pub(crate) struct AcquirerCore {
    transport: Arc<dyn ContractTransport>,
    cache: Arc<TransportCache>,
    limits: ContractLimits,
    fresh: AtomicUsize,
}

impl AcquirerCore {
    /// Construye el motor sobre infraestructura compartida.
    pub(crate) fn new(
        transport: Arc<dyn ContractTransport>,
        cache: Arc<TransportCache>,
        limits: ContractLimits,
    ) -> Self {
        Self {
            transport,
            cache,
            limits,
            fresh: AtomicUsize::new(0),
        }
    }

    /// La cache compartida, para inspección o precalentamiento.
    pub(crate) fn cache(&self) -> &Arc<TransportCache> {
        &self.cache
    }

    /// Cuántos recursos devolvieron bytes frescos en esta ronda.
    pub(crate) fn fresh_count(&self) -> usize {
        self.fresh.load(Ordering::Relaxed)
    }

    /// Adquiere un recurso siguiendo la semántica condicional del base.
    pub(crate) async fn acquire(
        &self,
        descriptor: &SourceDescriptor,
    ) -> Result<AcquiredSource, ContractError> {
        match fetch_conditional(
            self.transport.as_ref(),
            &self.cache,
            &self.limits,
            descriptor,
        )
        .await?
        {
            ConditionalFetch::Unchanged { body, digest } => {
                Ok(AcquiredSource::from_descriptor(descriptor, body, digest))
            }
            ConditionalFetch::Fresh { body, digest } => {
                self.fresh.fetch_add(1, Ordering::Relaxed);
                Ok(AcquiredSource::from_descriptor(descriptor, body, digest))
            }
        }
    }
}

/// Adquisición de un recurso sobre el transporte compartido.
///
/// Reutiliza la cache, los límites y la semántica condicional del base: una
/// petición por recurso, `304` servido desde los bytes cacheados, `404`/`410`/
/// `429`/`5xx` mapeados a los errores del base. No hay un segundo GET de
/// revalidación ni un fetch duplicado del mismo recurso.
pub struct CodexReleaseAcquirer {
    inner: AcquirerCore,
}

impl CodexReleaseAcquirer {
    /// Construye un adquisidor sobre infraestructura compartida.
    pub fn new(
        transport: Arc<dyn ContractTransport>,
        cache: Arc<TransportCache>,
        limits: ContractLimits,
    ) -> Self {
        Self {
            inner: AcquirerCore::new(transport, cache, limits),
        }
    }

    /// La cache compartida, para inspección o precalentamiento.
    pub fn cache(&self) -> &Arc<TransportCache> {
        self.inner.cache()
    }

    /// Envuelve un motor de la ronda en el adquisidor tipado.
    pub(super) fn from_core(inner: AcquirerCore) -> Self {
        Self { inner }
    }

    /// Cuántos recursos devolvieron bytes frescos en esta ronda.
    pub fn fresh_count(&self) -> usize {
        self.inner.fresh_count()
    }

    /// Adquiere un recurso siguiendo la semántica condicional del base.
    pub(super) async fn acquire(
        &self,
        descriptor: &SourceDescriptor,
    ) -> Result<Acquired, ContractError> {
        self.inner.acquire(descriptor).await
    }
}
