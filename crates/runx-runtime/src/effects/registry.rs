use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use super::{
    EffectAdmission, EffectOutputRequest, EffectPreparationOutcome, EffectReceiptRequest,
    EffectStepRequest, RuntimeEffect, RuntimeEffectError,
};

mod capabilities;

#[derive(Clone)]
pub struct RuntimeEffectRegistry {
    families: BTreeMap<&'static str, Arc<dyn RuntimeEffect>>,
}

impl RuntimeEffectRegistry {
    /// Standard portable local effect owners used by every operator surface.
    pub fn local() -> Result<Self, RuntimeEffectError> {
        Self::with_effect(crate::kernel::operation::OperationEffect::default())
    }

    /// The local effect owners of a host that lends its runs its control
    /// surface (control.md §7): its commands and views, through the `runx`
    /// connector.
    pub fn local_with_control(
        host: Arc<dyn crate::control::ControlHost>,
    ) -> Result<Self, RuntimeEffectError> {
        Self::with_effect(crate::kernel::operation::OperationEffect::with_control(
            host,
        ))
    }

    #[must_use]
    pub fn empty() -> Self {
        Self {
            families: BTreeMap::new(),
        }
    }

    pub fn with_effect<T>(effect: T) -> Result<Self, RuntimeEffectError>
    where
        T: RuntimeEffect + 'static,
    {
        let mut registry = Self::empty();
        registry.register_effect(effect)?;
        Ok(registry)
    }

    pub fn register_effect<T>(&mut self, effect: T) -> Result<(), RuntimeEffectError>
    where
        T: RuntimeEffect + 'static,
    {
        let family = effect.family();
        if self.families.contains_key(family) {
            return Err(RuntimeEffectError::DuplicateFamily {
                family: family.to_owned(),
            });
        }
        capabilities::validate_capabilities(family, effect.capabilities())?;
        for capability in effect.capabilities() {
            let definition = capability.definition();
            if crate::tools::native::is_core_tool(definition.id) {
                return Err(RuntimeEffectError::InvalidMetadata {
                    family: family.to_owned(),
                    message: format!("tool {} conflicts with a native tool", definition.id),
                });
            }
            if let Some(owner) = self.capability_owner(definition.id) {
                return Err(RuntimeEffectError::InvalidMetadata {
                    family: family.to_owned(),
                    message: format!(
                        "tool {} is already owned by effect family {owner}",
                        definition.id
                    ),
                });
            }
        }
        self.families.insert(family, Arc::new(effect));
        Ok(())
    }

    /// Replace one effect family while preserving every unrelated runtime
    /// effect. This is crate-private because only isolated runtime assembly
    /// (currently the deterministic test) may alter an already-wired
    /// registry.
    pub(crate) fn replace_effect<T>(&mut self, effect: T) -> Result<(), RuntimeEffectError>
    where
        T: RuntimeEffect + 'static,
    {
        self.families.remove(effect.family());
        self.register_effect(effect)
    }

    pub(crate) fn admit(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<Option<EffectAdmission>, RuntimeEffectError> {
        if let Some(effect) = self.resolved_effect(request)? {
            return effect.admit(request)?.map(Some).ok_or_else(|| {
                RuntimeEffectError::InvalidMetadata {
                    family: effect.family().to_owned(),
                    message: format!(
                        "resolved target for step {} belongs to this effect family but did not provide an admissible effect contract",
                        request.step.id
                    ),
                }
            });
        }
        Ok(None)
    }

    /// Authorize the step as the family that owns it admits it, with nothing
    /// charged or counted. A step no family owns can't be authorized.
    pub(crate) fn authorize(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<(), RuntimeEffectError> {
        self.resolved_effect(request)?
            .ok_or_else(|| RuntimeEffectError::MissingFamily {
                family: format!("the owner of step {}", request.step.id),
            })?
            .authorize(request)
    }

    /// Compare a read through its owning family. An unknown owner cannot
    /// establish freshness.
    pub(crate) fn read_unchanged(
        &self,
        request: EffectStepRequest<'_>,
        recorded_identity: &str,
        recorded_result: &str,
    ) -> Result<bool, RuntimeEffectError> {
        self.resolved_effect(request)?
            .ok_or_else(|| RuntimeEffectError::MissingFamily {
                family: format!("the owner of step {}", request.step.id),
            })?
            .read_unchanged(request, recorded_identity, recorded_result)
    }

    /// Admit what the step declares it may call, in every family, before any
    /// call is made.
    pub(crate) fn admit_declared(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<(), RuntimeEffectError> {
        self.families
            .values()
            .try_for_each(|effect| effect.admit_declared(request))
    }

    /// Which connector of the slot `key` serves the step's call of
    /// `operation`, from the family that holds connector instances.
    pub(crate) fn slot(
        &self,
        request: EffectStepRequest<'_>,
        key: &str,
        requirement: &runx_parser::ConnectorRequirement,
        operation: &runx_contracts::connector::OperationName,
    ) -> Result<super::SlotChoice, RuntimeEffectError> {
        self.families
            .values()
            .find_map(|effect| effect.slot(request, key, requirement, operation))
            .unwrap_or_else(|| {
                Err(RuntimeEffectError::MissingFamily {
                    family: format!("the holder of slot {key}'s connectors"),
                })
            })
    }

    /// The principal the run's instance of `connector` acts as, from the
    /// family that holds connector instances.
    pub(crate) fn principal(
        &self,
        request: EffectStepRequest<'_>,
        connector: &str,
        requirement: &runx_parser::ConnectorRequirement,
    ) -> Result<runx_contracts::JsonValue, RuntimeEffectError> {
        self.families
            .values()
            .find_map(|effect| effect.principal(request, connector, requirement))
            .unwrap_or_else(|| {
                Err(RuntimeEffectError::MissingFamily {
                    family: format!("the holder of connector {connector}'s instances"),
                })
            })
    }

    pub(crate) fn prepare_execution(
        &self,
        request: EffectStepRequest<'_>,
        admission: EffectAdmission,
        host: &mut dyn crate::Host,
    ) -> Result<EffectPreparationOutcome, RuntimeEffectError> {
        let effect = self.require_effect(admission.family())?;
        effect.prepare_execution(request.step, admission, host)
    }

    pub(crate) fn prepare_output(
        &self,
        request: EffectOutputRequest<'_>,
    ) -> Result<(), RuntimeEffectError> {
        let family = request.admission.family();
        self.require_effect(family)?.prepare_output(request)
    }

    pub(crate) fn finalize_output(
        &self,
        request: EffectReceiptRequest<'_>,
    ) -> Result<(), RuntimeEffectError> {
        let family = request.admission.family();
        self.require_effect(family)?.finalize_output(request)
    }

    pub(crate) fn persist(
        &self,
        request: EffectReceiptRequest<'_>,
    ) -> Result<Option<crate::kernel::custody::Settlement>, RuntimeEffectError> {
        let family = request.admission.family();
        self.require_effect(family)?.persist(request)
    }

    pub(crate) fn authority(
        &self,
        admission: &EffectAdmission,
    ) -> Result<crate::receipts::SealAuthority, RuntimeEffectError> {
        self.require_effect(admission.family())?
            .authority(admission)
    }

    fn resolved_effect(
        &self,
        request: EffectStepRequest<'_>,
    ) -> Result<Option<&dyn RuntimeEffect>, RuntimeEffectError> {
        let mut matched = self
            .families
            .values()
            .filter(|effect| effect.matches_target(request));
        let first = matched.next().map(Arc::as_ref);
        let Some(second) = matched.next() else {
            return Ok(first);
        };
        let first_family = first.map_or("unknown", RuntimeEffect::family);
        Err(RuntimeEffectError::InvalidMetadata {
            family: second.family().to_owned(),
            message: format!(
                "resolved target is claimed by both effect families {first_family} and {}",
                second.family()
            ),
        })
    }

    fn require_effect(
        &self,
        family: &'static str,
    ) -> Result<&dyn RuntimeEffect, RuntimeEffectError> {
        self.families.get(family).map(Arc::as_ref).ok_or_else(|| {
            RuntimeEffectError::MissingFamily {
                family: family.to_owned(),
            }
        })
    }
}

impl Default for RuntimeEffectRegistry {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Debug for RuntimeEffectRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let families = self.families.keys().copied().collect::<Vec<_>>();
        formatter
            .debug_struct("RuntimeEffectRegistry")
            .field("families", &families)
            .finish()
    }
}
