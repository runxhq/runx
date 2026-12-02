//! Admission contracts: the operation intent a call is admitted as, and the
//! `runx.readiness.v1` projection.
//!
//! An exact intent (operation, instance, target, payload digest) is admitted
//! or refused by the kernel. Anything less exact gets a [`Readiness`]
//! projection: could this requirement be admitted with the instances,
//! capabilities and delegations present. A projection is never an admission;
//! only a call is admitted.

use serde::{Deserialize, Serialize};

use crate::Reference;
use crate::connector::{
    ConnectorBinding, ConnectorName, CredentialName, Digest, EnvName, InstanceId, OperationName,
    Placement,
};
use crate::schema::{NonEmptyString, RunxSchema};

/// An operation call before admission: everything a grant, a delegation or
/// a person is asked to cover. Its digest is the one identity of the call:
/// the execution term, the approval, the idempotency key and the receipt all
/// bind it, so a call that changes in any of these fields is a new call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationIntent {
    pub connector: ConnectorName,
    pub manifest_digest: Digest,
    pub connector_digest: Digest,
    pub operation: OperationName,
    /// What the operation means: its verb, scopes, target and floors.
    pub operation_digest: Digest,
    /// The instance fixes the placement, principal and account.
    pub instance_id: InstanceId,
    pub target: NonEmptyString,
    pub payload_digest: Digest,
    /// Digest of the caller's request key; present for mutations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_key_digest: Option<Digest>,
    /// Present when the operation requires an amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<OperationAmount>,
    /// Digest of the approval text a person is shown, when the call is gated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_digest: Option<Digest>,
    /// Digest of the act the call performs, when its caller states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_digest: Option<Digest>,
    /// Digest of the record the call claims before it acts, when it claims
    /// one: an append to its own package's store, made after approval and
    /// before the act, which refuses the act when the record moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_digest: Option<Digest>,
}

/// An exact amount an operation moves, in the provider's smallest unit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationAmount {
    pub units: u64,
    pub unit: NonEmptyString,
}

/// The checks admission runs, in order; each refuses before the next.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, RunxSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionCheck {
    /// The connector is the required one, or one the requirement allows, and
    /// the operation is listed.
    Requirement,
    /// The requirement resolves to one available instance.
    Instance,
    /// The instance's capability covers the operation's scopes and target.
    Capability,
    /// Every delegation link from principal to actor covers the intent.
    Delegation,
    /// The call fits what is left of the run's money limit. Checked only when
    /// the run sets one.
    Cost,
    /// Approval evidence satisfies the operation's approval floor.
    Approval,
    /// The instance's placement implements the operation.
    Implementation,
    /// The use's declared tolerance is within the operation's guarantees.
    Tolerance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Pass,
    Fail,
    /// Evidence is still owed: approval for an admission, or anything that
    /// depends on the exact call for a readiness projection.
    Required,
    /// Not evaluated: an earlier check failed, or the check needs the exact call.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct AdmissionReason {
    pub check: AdmissionCheck,
    pub outcome: CheckOutcome,
    pub detail: NonEmptyString,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<Reference>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
#[runx_schema(id = "runx.readiness.v1")]
pub struct Readiness {
    /// The skill requirement key.
    pub requirement: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<ConnectorName>,
    pub operation: OperationName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<InstanceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
    /// True when no check failed. Approval may still be owed at call time.
    pub ready: bool,
    pub reasons: Vec<AdmissionReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<ConnectorSetupRequirement>,
    /// What the provider charges per call, when the operation declares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<crate::connector::OperationCost>,
}

/// A prerequisite the host can help the operator satisfy before execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupRequirement {
    Connector {
        readiness: Box<Readiness>,
    },
    WorkspaceFile {
        skill: String,
        method: String,
        input: NonEmptyString,
        path: String,
        guidance: NonEmptyString,
    },
    SkillRecord {
        skill: String,
        method: String,
        key: String,
        guidance: NonEmptyString,
        configure: SetupConfiguration,
    },
    Model {
        guidance: NonEmptyString,
    },
    Environment {
        skill: String,
        method: String,
        variables: Vec<String>,
    },
    /// A slot several connectors fill, none of which can serve its call now:
    /// connecting any one of them answers it (skill-composition §7.2.5).
    Slot {
        slot: NonEmptyString,
        operation: OperationName,
        /// Each connector of the slot in the order runx tries them: why it
        /// can't serve now, what a call costs, and, where connecting it
        /// would let it serve, how.
        choices: Vec<Readiness>,
        /// The money limit the run states, in micro-USD; absent where it
        /// states none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        money_limit_micro_usd: Option<u64>,
    },
}

impl SetupRequirement {
    pub fn connector(&self) -> Option<&ConnectorSetupRequirement> {
        match self {
            Self::Connector { readiness } => readiness.setup.as_ref(),
            _ => None,
        }
    }

    /// Each connection that answers this requirement: its one connector's,
    /// or any one of a slot's.
    pub fn connector_setups(&self) -> impl Iterator<Item = &ConnectorSetupRequirement> {
        let choices: &[Readiness] = match self {
            Self::Slot { choices, .. } => choices,
            _ => &[],
        };
        self.connector()
            .into_iter()
            .chain(choices.iter().filter_map(|choice| choice.setup.as_ref()))
    }
}

/// One consent covers every operation of one declared use: the use runs
/// under one selection, so its operations are asked for together, whatever
/// each one's target, and only what serves all of them is offered. Each
/// operation stays visible while that consent is offered once. A target is
/// kept where every operation names the same one; a consent that must serve
/// several isn't narrowed to one. A use keeps its own account, so two uses
/// of one provider can each name a different one. Operations no use names
/// group only where they agree in full.
pub fn group_setup_requirements(requirements: &mut [SetupRequirement]) {
    let mut groups = Vec::<ConnectorSetupRequirement>::new();
    let compatible = |a: &ConnectorSetupRequirement, b: &ConnectorSetupRequirement| {
        a.uses == b.uses
            && a.binding == b.binding
            && a.parameters == b.parameters
            && a.pinned == b.pinned
            && if a.uses.is_empty() {
                a.target == b.target && a.choices == b.choices && a.reason == b.reason
            } else {
                a.choices.iter().any(|choice| b.choices.contains(choice))
            }
    };
    for setup in requirements.iter().filter_map(SetupRequirement::connector) {
        if let Some(group) = groups.iter_mut().find(|group| compatible(group, setup)) {
            group.scopes.extend(setup.scopes.iter().cloned());
            group.scopes.sort();
            group.scopes.dedup();
            group
                .instances
                .retain(|candidate| setup.instances.contains(candidate));
            group
                .choices
                .retain(|choice| setup.choices.contains(choice));
            group.stored.extend(setup.stored.iter().cloned());
            group.stored.sort();
            group.stored.dedup();
            if group.target != setup.target {
                group.target = None;
            }
        } else {
            groups.push(setup.clone());
        }
    }
    for requirement in requirements {
        if let SetupRequirement::Connector { readiness } = requirement
            && let Some(setup) = &mut readiness.setup
            && let Some(group) = groups.iter().find(|group| compatible(group, setup))
        {
            setup.clone_from(group);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct SetupConfiguration {
    pub package_digest: String,
    pub skill_scope: String,
    pub method: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_name: Option<String>,
    pub inputs: crate::JsonObject,
    /// Input schema of the exact configuration method, including its
    /// cross-field constraints. Older waits may carry only the input seeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<crate::JsonObject>,
}

/// A prerequisite explicitly declared by a method when its operations and
/// inputs do not describe the required workspace state by themselves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MethodPrerequisite {
    /// Another method whose setup is required before the loop starts.
    LoopAction { method: NonEmptyString },
    WorkspaceFile {
        input: NonEmptyString,
        guidance: NonEmptyString,
    },
    SkillRecord {
        input: NonEmptyString,
        stream: NonEmptyString,
        event_type: NonEmptyString,
        schema: crate::PacketId,
        configure: NonEmptyString,
        version_input: NonEmptyString,
        guidance: NonEmptyString,
    },
}

/// The repair a caller can offer for an unavailable connector instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectorSetupRequirement {
    pub binding: ConnectorBinding,
    /// Stable requirement addresses under the subject's pinned method or feed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<NonEmptyString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<ConnectionSelection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<ConnectionSelection>,
    /// The keys the runx host already holds for this connector's credential, by the names they're stored under: one
    /// its instances bound before is offered to bind again for everything this use asks, so nobody types its name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stored: Vec<crate::connector::SecretName>,
    /// The package scope in which this connector resolved, when acting from a skill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_scope: Option<String>,
    pub reason: ConnectorSetupReason,
    /// The operation's exact rendered target, when it is known at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<NonEmptyString>,
    /// The connector's declared schema for ordinary instance parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<crate::JsonObject>,
    pub scopes: Vec<NonEmptyString>,
    pub choices: Vec<ConnectorSetupChoice>,
}

/// One confirmed instance pinned to a declared use. Admission still checks
/// the instance, its authority and the exact operation before acting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSelection {
    pub instance_id: crate::connector::InstanceId,
    pub principal: NonEmptyString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<NonEmptyString>,
    pub binding_digest: crate::Digest,
}

impl ConnectionSelection {
    pub fn of(
        instance: &crate::ConnectorInstance,
    ) -> Result<Self, crate::connector::ConnectorDigestError> {
        Ok(Self {
            instance_id: instance.instance_id.clone(),
            principal: instance.principal_uri.clone(),
            account: instance.account_id.clone(),
            binding_digest: instance.binding_digest()?,
        })
    }

    /// A verified provider account may be reconnected under a new grant.
    /// A stored credential's principal names the same secret in the runx
    /// home even when a new connector revision needs its own instance.
    /// Other unverified selections must keep their exact instance.
    pub fn same_account(&self, other: &Self) -> bool {
        self.principal == other.principal
            && match (&self.account, &other.account) {
                (Some(left), Some(right)) => left == right,
                (None, None) => {
                    self.instance_id == other.instance_id
                        || self
                            .principal
                            .as_str()
                            .starts_with(crate::connector_instance::LOCAL_SECRET_PRINCIPAL_PREFIX)
                }
                _ => false,
            }
    }
}

pub type ConnectionSelections = std::collections::BTreeMap<NonEmptyString, ConnectionSelection>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorSetupReason {
    MissingInstance,
    AmbiguousCredential,
    UnusableCredential,
    RevokedInstance,
    StaleBinding,
    MissingScopes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, RunxSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConnectorSetupChoice {
    /// Recheck the grant the host committed after its credential is restored.
    RestoreHostedGrant {
        grant_id: NonEmptyString,
    },
    ConfirmLocalSession,
    BindCredential {
        credential: CredentialName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variable: Option<EnvName>,
    },
    BeginConnect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential: Option<CredentialName>,
    },
    /// Connect the provider account: the person consents in a browser, and
    /// this runx holds the connection and refreshes it.
    Connect,
}

#[cfg(test)]
mod tests {
    use super::{SetupRequirement, group_setup_requirements};

    fn row(use_: &str, operation: &str, scope: &str) -> serde_json::Result<SetupRequirement> {
        let digest = format!("sha256:{}", "a".repeat(64));
        serde_json::from_value(serde_json::json!({
            "kind": "connector",
            "readiness": {
                "requirement": use_,
                "connector": "nitrosend",
                "operation": operation,
                "ready": false,
                "reasons": [],
                "setup": {
                    "binding": {
                        "connector": "nitrosend",
                        "manifest_digest": digest,
                        "connector_digest": digest,
                    },
                    "uses": [format!("launch/{use_}=nitrosend")],
                    "reason": "missing_instance",
                    "scopes": [scope],
                    "choices": [{"kind": "confirm_local_session"}],
                },
            },
        }))
    }

    fn shown(requirements: &[SetupRequirement]) -> Vec<(Vec<String>, Vec<String>)> {
        requirements
            .iter()
            .filter_map(SetupRequirement::connector)
            .map(|setup| {
                let strings = |values: &[crate::schema::NonEmptyString]| {
                    values
                        .iter()
                        .map(|value| value.as_str().to_owned())
                        .collect()
                };
                (strings(&setup.uses), strings(&setup.scopes))
            })
            .collect()
    }

    /// Two operations of one use with their own targets are one consent,
    /// asked for both scopes and narrowed to neither target, and offered
    /// only an instance that serves both.
    #[test]
    fn a_use_is_one_consent_whatever_each_operation_targets() -> serde_json::Result<()> {
        let mut activity = row("operator", "activity.read", "activity.read")?;
        let mut onboarding = row("operator", "onboarding.read", "onboarding.read")?;
        let both = serde_json::json!({
            "instance_id": "setup.both", "principal": "runx:principal:both",
            "binding_digest": format!("sha256:{}", "b".repeat(64)),
        });
        let one = serde_json::json!({
            "instance_id": "setup.one", "principal": "runx:principal:one",
            "binding_digest": format!("sha256:{}", "c".repeat(64)),
        });
        for (requirement, target, offered) in [
            (
                &mut activity,
                "operator://activity",
                vec![both.clone(), one],
            ),
            (&mut onboarding, "operator://onboarding", vec![both.clone()]),
        ] {
            let setup = match requirement {
                SetupRequirement::Connector { readiness } => readiness.setup.as_mut(),
                _ => None,
            }
            .ok_or_else(|| <serde_json::Error as serde::de::Error>::custom("no setup"))?;
            setup.target = crate::schema::NonEmptyString::new(target.to_owned());
            setup.instances = serde_json::from_value(serde_json::Value::Array(offered))?;
        }
        let mut requirements = vec![activity, onboarding];
        group_setup_requirements(&mut requirements);
        let setups = requirements
            .iter()
            .filter_map(SetupRequirement::connector)
            .collect::<Vec<_>>();
        assert_eq!(setups[0], setups[1]);
        assert_eq!(setups[0].target, None);
        assert_eq!(
            shown(&requirements)[0].1,
            ["activity.read".to_owned(), "onboarding.read".to_owned()]
        );
        assert_eq!(
            setups[0].instances,
            serde_json::from_value::<Vec<super::ConnectionSelection>>(serde_json::json!([both]))?
        );
        Ok(())
    }

    #[test]
    fn two_uses_of_one_provider_keep_their_own_account_choice() -> serde_json::Result<()> {
        let mut requirements = vec![
            row("mail", "message.read", "mail.read")?,
            row("mail", "eligibility.read", "eligibility.read")?,
            row("inbox", "message.read", "mail.read")?,
        ];
        group_setup_requirements(&mut requirements);
        let mail = (
            vec!["launch/mail=nitrosend".to_owned()],
            vec!["eligibility.read".to_owned(), "mail.read".to_owned()],
        );
        let inbox = (
            vec!["launch/inbox=nitrosend".to_owned()],
            vec!["mail.read".to_owned()],
        );
        assert_eq!(shown(&requirements), [mail.clone(), mail, inbox]);
        Ok(())
    }
}
