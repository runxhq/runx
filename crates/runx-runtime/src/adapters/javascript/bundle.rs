use std::collections::{BTreeMap, BTreeSet, VecDeque};

use runx_contracts::javascript_worker::InvocationLimits;

use super::PreparedJavaScriptInvocation;
use crate::{RuntimeError, SkillInvocation};

/// The invocation's module and every module it reaches, from `loaded`, the
/// validated package it runs from.
pub(super) fn validated_module(
    request: &SkillInvocation,
    loaded: &crate::LoadedSkillPackage,
) -> Result<PreparedJavaScriptInvocation, RuntimeError> {
    let worker = super::worker(request)?;
    let entry_module = package_relative(
        profile_directory(loaded.profile_path.as_deref()),
        &worker.module,
    );
    let modules = reachable_modules(&loaded.package, &entry_module)?;
    let limits = invocation_limits(worker.cpu_seconds, worker.memory_mb)?;
    Ok(PreparedJavaScriptInvocation {
        entry_module,
        export_name: worker
            .export
            .clone()
            .unwrap_or_else(|| "default".to_owned()),
        modules,
        environment: crate::execution_environment::resolve_environment(
            &worker.environment,
            &request.env,
            &request.skill_directory,
        )?,
        worker_path: request.env.get(super::WORKER_PATH_ENV).cloned(),
        limits,
    })
}

/// A script step's module and every module it reaches, from `loaded`, the
/// validated package its run admitted.
pub(super) fn validated_script(
    script: &runx_parser::ScriptStep,
    loaded: &crate::LoadedSkillPackage,
    worker_path: Option<String>,
) -> Result<super::PreparedScript, RuntimeError> {
    let entry_module = package_relative(
        profile_directory(loaded.profile_path.as_deref()),
        &script.module,
    );
    let modules = reachable_modules(&loaded.package, &entry_module)?;
    Ok(super::PreparedScript {
        entry_module,
        export_name: script
            .export
            .clone()
            .unwrap_or_else(|| "default".to_owned()),
        modules,
        worker_path,
        limits: invocation_limits(script.cpu_seconds, script.memory_mb)?,
        max_calls: script.max_calls,
    })
}

/// The limits a tool or step declared over the defaults: its CPU time, of
/// any length, and its heap, of any size.
fn invocation_limits(
    cpu_seconds: Option<u64>,
    memory_mb: Option<u64>,
) -> Result<InvocationLimits, RuntimeError> {
    let mut limits = InvocationLimits::default();
    if let Some(memory_mb) = memory_mb {
        limits.heap_bytes =
            memory_mb
                .checked_mul(1024 * 1024)
                .ok_or_else(|| RuntimeError::JavaScriptWorker {
                    message: "JavaScript heap overflowed bytes".to_owned(),
                })?;
    }
    if let Some(cpu_seconds) = cpu_seconds {
        limits.cpu_milliseconds =
            Some(
                cpu_seconds
                    .checked_mul(1_000)
                    .ok_or_else(|| RuntimeError::JavaScriptWorker {
                        message: "JavaScript CPU limit overflowed milliseconds".to_owned(),
                    })?,
            );
    }
    limits
        .validate()
        .map_err(|error| RuntimeError::JavaScriptWorker {
            message: format!("JavaScript invocation limits are invalid: {error}"),
        })
}

fn reachable_modules(
    package: &runx_parser::ValidatedSkillPackage,
    entry_module: &str,
) -> Result<BTreeMap<String, String>, RuntimeError> {
    if !package.javascript_modules.contains_key(entry_module) {
        return Err(RuntimeError::InvalidProcessInvocation {
            message: format!(
                "javascript entry module {entry_module:?} is not in the aggregate validated package bundle"
            ),
        });
    }
    let mut queue = VecDeque::from([entry_module.to_owned()]);
    let mut seen = BTreeSet::new();
    let mut modules = BTreeMap::new();
    while let Some(path) = queue.pop_front() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let metadata = package.javascript_modules.get(&path).ok_or_else(|| {
            RuntimeError::InvalidProcessInvocation {
                message: format!("validated JavaScript dependency {path:?} is missing"),
            }
        })?;
        let source =
            package
                .file_text(&path)
                .ok_or_else(|| RuntimeError::InvalidProcessInvocation {
                    message: format!(
                        "validated JavaScript dependency {path:?} is not UTF-8 source"
                    ),
                })?;
        modules.insert(path.clone(), source.to_owned());
        for specifier in &metadata.imports {
            queue.push_back(
                runx_parser::resolve_javascript_module_import(&path, specifier)
                    .map_err(RuntimeError::from)?,
            );
        }
    }
    Ok(modules)
}

fn profile_directory(profile_path: Option<&str>) -> &str {
    profile_path
        .and_then(runx_parser::profile_directory)
        .unwrap_or("")
}

fn package_relative(directory: &str, path: &str) -> String {
    if directory.is_empty() {
        path.to_owned()
    } else {
        format!("{directory}/{path}")
    }
}
