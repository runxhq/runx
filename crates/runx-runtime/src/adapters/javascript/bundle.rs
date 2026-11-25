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
    let limits = invocation_limits(
        Declared {
            cpu_seconds: worker.cpu_seconds,
            memory_mb: worker.memory_mb,
            stack_mb: worker.stack_mb,
        },
        &request.env,
    )?;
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
    env: &BTreeMap<String, String>,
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
        worker_path: env.get(super::WORKER_PATH_ENV).cloned(),
        limits: invocation_limits(
            Declared {
                cpu_seconds: script.cpu_seconds,
                memory_mb: script.memory_mb,
                stack_mb: script.stack_mb,
            },
            env,
        )?,
        max_calls: script.max_calls,
    })
}

/// What a tool or step declared of the limits its invocation runs under.
#[derive(Clone, Copy, Default)]
pub(super) struct Declared {
    pub cpu_seconds: Option<u64>,
    pub memory_mb: Option<u64>,
    pub stack_mb: Option<u64>,
}

/// The limits an invocation runs under: its CPU time, of any length, when its
/// tool or step declared one; its heap and stack, of any size, as declared,
/// else the operator's `max.js_heap_mb` and `max.js_stack_mb`; and the
/// operator's `max.js_input_mb` of source, input and output.
pub(super) fn invocation_limits(
    declared: Declared,
    env: &BTreeMap<String, String>,
) -> Result<InvocationLimits, RuntimeError> {
    use crate::settings::Size;
    let worker = |message: String| RuntimeError::JavaScriptWorker { message };
    let setting = |size: Size| size.bytes(env).map_err(|error| worker(error.to_string()));
    let declared_bytes = |megabytes: Option<u64>, what: &str| {
        megabytes
            .map(|megabytes| {
                megabytes
                    .checked_mul(1024 * 1024)
                    .ok_or_else(|| worker(format!("JavaScript {what} overflowed bytes")))
            })
            .transpose()
    };
    let io = setting(Size::JsInput)?;
    let mut limits = InvocationLimits {
        source_bytes: io,
        input_bytes: io,
        output_bytes: io,
        heap_bytes: match declared_bytes(declared.memory_mb, "heap")? {
            Some(bytes) => bytes,
            None => setting(Size::JsHeap)? as u64,
        },
        stack_bytes: match declared_bytes(declared.stack_mb, "stack")? {
            Some(bytes) => usize::try_from(bytes).unwrap_or(usize::MAX),
            None => setting(Size::JsStack)?,
        },
        ..InvocationLimits::default()
    };
    if let Some(cpu_seconds) = declared.cpu_seconds {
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
