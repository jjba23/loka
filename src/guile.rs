// loka -- a lock screen and session authenticator written in Rust, GTK4 and
// GNU Guile Scheme
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! A small, safe Guile runtime for loading loka's real Scheme configuration.
//!
//! A lock screen is configured by a Scheme program, not by another process:
//! this module starts libguile, evaluates the settings file and reads the alist
//! `(loka config)` produces.
//!
//! The boundary has three rules:
//!
//! 1. A [`Guile`] handle is created once, on the main thread, and never moved.
//! 2. Every `SCM` that survives more than one C call is rooted with
//!    `scm_gc_protect_object`; values are converted to Rust data immediately.
//! 3. A Scheme exception is caught at the boundary and becomes a Rust
//!    `Result`; it never unwinds through GTK or Rust frames.
//!
//! The FFI declarations live in `sys.rs`, behind safe functions.  This module
//! uses no unsafe blocks except the two `extern "C"` callbacks Guile calls
//! back into; the C ABI stays in one reviewable place.

mod sys;

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use crate::settings::Settings;
use crate::theme::Theme;

/// A Scheme value as Rust data.  Only the shapes the settings use are named;
/// everything else is [`SchemeValue::Other`] and is ignored by the caller.
#[derive(Debug, Clone, PartialEq)]
pub enum SchemeValue {
    Bool(bool),
    Integer(i64),
    Text(String),
    Symbol(String),
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuileError {
    Initialization(String),
    Evaluation(String),
}

impl std::fmt::Display for GuileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GuileError::Initialization(message) | GuileError::Evaluation(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for GuileError {}

static INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A protected Scheme object.  `scm_gc_protect_object` keeps it alive until
/// this value is dropped, even if no Rust reference to it remains.
struct Root {
    value: sys::Scm,
}

impl Root {
    fn new(value: sys::Scm) -> Self {
        sys::protect(value);

        Self { value }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        sys::unprotect(self.value);
    }
}

struct BodyContext<'a> {
    body: &'a mut dyn FnMut() -> sys::Scm,
}

struct HandlerContext {
    failed: bool,
    false_value: sys::Scm,
    describe: sys::Scm,
    message: Cell<Option<String>>,
}

unsafe extern "C" fn catch_body(data: *mut libc::c_void) -> sys::Scm {
    let context = unsafe { &mut *(data as *mut BodyContext<'_>) };

    (context.body)()
}

unsafe extern "C" fn catch_handler(
    data: *mut libc::c_void,
    _tag: sys::Scm,
    args: sys::Scm,
) -> sys::Scm {
    let context = unsafe { &mut *(data as *mut HandlerContext) };

    context.failed = true;

    // A caught exception is only useful if the reason survives.  `describe`
    // writes the handler's argument list with `write`, so a malformed settings
    // file is reported with the offending form, not just "it raised".
    let displayed = sys::call_1(context.describe, args);

    context.message.set(sys::text(displayed));

    context.false_value
}

/// The Guile runtime is global and thread-affine.  A handle is deliberately
/// neither Send nor Sync; call it from the thread that initialized it.
pub struct Guile {
    true_value: sys::Scm,
    false_value: sys::Scm,
    describe: Root,
    symbol_predicate: Root,
    _thread_bound: PhantomData<*mut ()>,
}

impl Guile {
    /// Starts Guile on this thread and puts `load_paths` first on `%load-path`.
    ///
    /// Calling this twice in one process is a Guile-level error, so the second
    /// call answers an error instead of initializing the runtime again.
    pub fn init(load_paths: &[PathBuf]) -> Result<Self, GuileError> {
        if INITIALIZED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return Err(GuileError::Initialization(
                "Guile was already initialized in this process".to_owned(),
            ));
        }

        sys::init();

        let true_value = eval_raw("#t")?;
        let false_value = eval_raw("#f")?;
        let describe = Root::new(eval_raw(
            "(lambda (args) (with-output-to-string (lambda () (write args))))",
        )?);
        let symbol_predicate = Root::new(eval_raw("(lambda (value) (symbol? value))")?);

        let runtime = Self {
            true_value,
            false_value,
            describe,
            symbol_predicate,
            _thread_bound: PhantomData,
        };

        if !load_paths.is_empty() {
            let literals: Vec<String> = load_paths
                .iter()
                .filter_map(|path| path.to_str())
                .map(scheme_string_literal)
                .collect();

            if !literals.is_empty() {
                runtime.eval(&format!(
                    "(set! %load-path (append (list {}) %load-path))",
                    literals.join(" ")
                ))?;
            }
        }

        Ok(runtime)
    }

    /// Evaluate Scheme source, turning an exception into an error.
    pub fn eval(&self, source: &str) -> Result<(), GuileError> {
        let source = CString::new(source)
            .map_err(|_| GuileError::Evaluation("Scheme source contains a NUL byte".to_owned()))?;

        self.catch(|| Ok(sys::eval(&source))).map(|_| ())
    }

    /// The lock screen's settings: `(loka config)`'s language over the theme.
    ///
    /// `config` is the `--config` file, and it is evaluated as a program:
    /// it says `(use-modules (loka config))` for itself and calls `loka!`,
    /// exactly as a script would, because that is the whole point of a program
    /// reading its own settings.  The source is read here rather than handed to
    /// Scheme's `load`, which keeps a compiled copy per path in `~/.cache/guile`
    /// and decides whether it is fresh from a one-second timestamp, so two saves
    /// in the same second can read yesterday's settings.
    ///
    /// Every read starts from the module's defaults, so a settings file that
    /// names two keys cannot inherit the previous read's third one.  A missing
    /// file is not an error: it answers the defaults, which is what a lock
    /// screen with nothing configured draws.
    pub fn settings(&self, config: &Path) -> Result<Settings, GuileError> {
        self.eval("(use-modules (loka theme) (loka config))")?;
        self.reset_theme()?;

        if !config.is_file() {
            return Ok(Settings::defaults(config));
        }

        self.eval(&read(config)?)?;

        let entries = self.public_alist(c"loka config", c"loka-settings")?;

        Ok(Settings::from_alist(config.to_path_buf(), &entries))
    }

    /// Read the lock theme, optionally after evaluating `config`.
    ///
    /// This is the `(loka theme)` module on its own: `config` is evaluated
    /// *inside* that module, so a theme file can call `configure-lock!` with no
    /// import of its own.  A missing file is not an error: the module's defaults
    /// are the theme.  A file that raises is an error, and the caller falls back
    /// to [`Theme::default`] rather than presenting a lock with half a theme.
    pub fn theme(&self, config: Option<&Path>) -> Result<Theme, GuileError> {
        self.eval("(use-modules (loka theme))")?;

        // Each read starts from the module's defaults, so a configuration that
        // sets two keys cannot inherit the previous read's third one.
        self.reset_theme()?;

        if let Some(config) = config.filter(|path| path.is_file()) {
            self.eval_in_theme(config)?;
        }

        let entries = self.public_alist(c"loka theme", c"lock-theme")?;

        Ok(Theme::from_alist(&entries))
    }

    /// Evaluate one file inside `(loka theme)`, one C call after another.
    ///
    /// A theme file written against the module names `configure-lock!` without
    /// importing anything, which is what the module being current is for.  The
    /// source, not the path, is evaluated, for the reason [`Self::settings`]
    /// gives.
    fn eval_in_theme(&self, config: &Path) -> Result<(), GuileError> {
        let source = read(config)?;
        let module = self.catch(|| Ok(sys::resolve_module(c"loka theme")))?;

        if module == self.false_value {
            return Err(GuileError::Evaluation(
                "could not resolve the (loka theme) module".to_owned(),
            ));
        }

        let _module = Root::new(module);
        let previous = sys::set_current_module(module);
        let evaluated = self.eval(&source);

        sys::set_current_module(previous);
        evaluated
    }

    /// Forget every `configure-lock!` call, so this read starts from the
    /// defaults the installed module carries.
    fn reset_theme(&self) -> Result<(), GuileError> {
        let reset = self.catch(|| {
            let procedure = sys::public_ref(c"loka theme", c"reset-lock-theme!");

            Ok(sys::call_0(procedure))
        })?;
        let _reset = Root::new(reset);

        Ok(())
    }

    /// Call a zero-argument procedure in `module` and walk the alist it
    /// answers.
    fn public_alist(
        &self,
        module: &CStr,
        name: &CStr,
    ) -> Result<Vec<(String, SchemeValue)>, GuileError> {
        let value = self.catch(|| {
            let procedure = sys::public_ref(module, name);

            Ok(sys::call_0(procedure))
        })?;
        let _value = Root::new(value);

        self.alist(value)
    }

    fn catch(
        &self,
        mut body: impl FnMut() -> Result<sys::Scm, GuileError>,
    ) -> Result<sys::Scm, GuileError> {
        let mut body_error = None;
        let mut body_function = || match body() {
            Ok(value) => value,
            Err(error) => {
                body_error = Some(error);
                self.false_value
            }
        };
        let mut body_context = BodyContext {
            body: &mut body_function,
        };
        let mut handler_context = HandlerContext {
            failed: false,
            false_value: self.false_value,
            describe: self.describe.value,
            message: Cell::new(None),
        };

        let value = sys::internal_catch(
            self.true_value,
            catch_body,
            (&mut body_context as *mut BodyContext<'_>).cast(),
            catch_handler,
            (&mut handler_context as *mut HandlerContext).cast(),
        );

        if let Some(error) = body_error {
            Err(error)
        } else if handler_context.failed {
            let detail = handler_context.message.take();
            let message = detail
                .filter(|detail| !detail.trim().is_empty())
                .map(|detail| format!("Scheme raised an exception: {detail}"))
                .unwrap_or_else(|| "Scheme raised an exception".to_owned());

            Err(GuileError::Evaluation(message))
        } else {
            Ok(value)
        }
    }

    fn text(&self, value: sys::Scm) -> Result<String, GuileError> {
        sys::text(value).ok_or_else(|| {
            GuileError::Evaluation("Scheme string could not be encoded as UTF-8".to_owned())
        })
    }

    fn symbol_text(&self, value: sys::Scm) -> Result<String, GuileError> {
        let string = self.catch(|| Ok(sys::symbol_to_string(value)))?;

        self.text(string)
    }

    fn value(&self, value: sys::Scm) -> Result<SchemeValue, GuileError> {
        if sys::is_bool(value) {
            return Ok(SchemeValue::Bool(value != self.false_value));
        }

        if sys::is_exact_integer(value) {
            return Ok(SchemeValue::Integer(sys::to_int64(value)));
        }

        if sys::is_string(value) {
            return Ok(SchemeValue::Text(self.text(value)?));
        }

        let is_symbol = self.catch(|| Ok(sys::call_1(self.symbol_predicate.value, value)))?;

        if is_symbol != self.false_value {
            return Ok(SchemeValue::Symbol(self.symbol_text(value)?));
        }

        Ok(SchemeValue::Other)
    }

    fn alist(&self, alist: sys::Scm) -> Result<Vec<(String, SchemeValue)>, GuileError> {
        let mut values = Vec::new();
        let mut cursor = alist;
        let mut seen = 0usize;

        while sys::is_pair(cursor) {
            let entry = sys::car(cursor);

            if sys::is_pair(entry) {
                let key = sys::car(entry);
                let value = sys::cdr(entry);

                values.push((self.symbol_text(key)?, self.value(value)?));
            }

            cursor = sys::cdr(cursor);
            seen += 1;

            if seen > 4096 {
                return Err(GuileError::Evaluation(
                    "Scheme alist is longer than the bridge allows".to_owned(),
                ));
            }
        }

        Ok(values)
    }
}

/// One file's Scheme source, ready to be evaluated in place of `load`.
fn read(config: &Path) -> Result<String, GuileError> {
    std::fs::read_to_string(config).map_err(|error| {
        GuileError::Evaluation(format!("could not read {}: {error}", config.display()))
    })
}

fn eval_raw(code: &str) -> Result<sys::Scm, GuileError> {
    let code = CString::new(code)
        .map_err(|_| GuileError::Evaluation("Scheme source contains a NUL byte".to_owned()))?;
    let value = sys::eval(&code);

    if value.is_null() {
        Err(GuileError::Evaluation(
            "Scheme evaluator returned no value".to_owned(),
        ))
    } else {
        Ok(value)
    }
}

/// `value` as a double-quoted Scheme string literal: the one escape hatch used
/// for paths, which may contain quotes or backslashes.
pub fn scheme_string_literal(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);

    escaped.push('"');

    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            other => escaped.push(other),
        }
    }

    escaped.push('"');

    escaped
}

#[cfg(test)]
mod tests {
    use super::scheme_string_literal;

    #[test]
    fn literals_are_escaped() {
        assert_eq!(scheme_string_literal("a\"b"), "\"a\\\"b\"");
        assert_eq!(scheme_string_literal("a\\b"), "\"a\\\\b\"");
    }
}
