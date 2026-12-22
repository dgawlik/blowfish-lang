//! Type-checking and effect-checking for Blowfish's structured concurrency
//! primitives (`spawn` expressions and handle methods).
//!
//! A worker is a lifted effectful closure. Its single optional [`HandleKind::Inbox`]
//! parameter and the returned [`HandleKind::Thread`] handle share the same
//! message-type inference variable until specialization or end-of-SCC defaulting.
//!
//! # Responsibilities
//!
//! - Enforce that concurrency operations occur inside effectful functions or
//!   closures, recording [`EffectTag::Conc`] (and propagating any effects from
//!   `ask` / `ask_timeout` request-builder closures).
//! - Maintain `Inbox` confinement so inbox handles stay in their owning worker's
//!   execution frame rather than escaping through captures or arbitrary expressions.
//! - Type-check `spawn` expressions via [`TypeChecker::check_spawn`] and method
//!   calls on `Thread`, `Inbox`, and `Reply` handles via [`TypeChecker::concurrent_method`],
//!   producing [`TypedExprKind::CtorCall`] nodes backed by [`ConcOp`].

use super::*;
use bf_diagnostics::Spanned;

/// Constructs a closed sum type (`open_var: None`) representing the outcome of
/// a concurrency operation.
///
/// The resulting [`Ty::Variant`] contains one single-payload success arm named
/// `success` carrying `value`, plus one zero-payload arm for every tag in
/// `errors`.
///
/// # Arguments
///
/// - `success`: Variant tag name for the successful outcome (e.g., `"Ok"` or `"Msg"`).
/// - `value`: Payload type wrapped by the `success` arm.
/// - `errors`: Tag names for zero-payload failure arms (e.g., `"Closed"`, `"Timeout"`).
///
/// # Returns
///
/// A closed [`Ty::Variant`] containing the success and error arms.
fn result(success: &str, value: Ty, errors: &[&str]) -> Ty {
    let mut arms = BTreeMap::from([(success.to_owned(), vec![value])]);
    for tag in errors {
        arms.insert((*tag).to_owned(), Vec::new());
    }
    Ty::Variant {
        arms,
        open_var: None,
    }
}

impl TypeChecker<'_> {
    /// Reports whether `expr` is a direct identifier referencing an `Inbox`
    /// binding declared in the current execution frame.
    ///
    /// A local alias (`let`) or a synchronous helper call with an explicit
    /// non-`mut` `Inbox` parameter stays in the same frame of execution, whereas
    /// capturing an inbox from an outer scope does not. Callers in `lib.rs` and
    /// `patterns.rs` use this predicate to bypass the unconditional
    /// `E_INBOX_ESCAPE` check performed by `check_expr` and invoke
    /// `check_expr_inner` directly.
    ///
    /// # Arguments
    ///
    /// - `expr`: Expression to inspect before general type-checking.
    ///
    /// # Returns
    ///
    /// `true` if `expr` is an identifier that resolves via
    /// `lookup_local_readonly` (within the current scope floor) to a
    /// [`HandleKind::Inbox`] handle; `false` otherwise.
    pub(super) fn local_inbox(&self, expr: &ast::Expr) -> bool {
        matches!(&expr.kind,ast::ExprKind::Ident(name) if self.lookup_local_readonly(name)
            .is_some_and(|b|matches!(self.subst.resolve(&b.ty),Ty::Handle(HandleKind::Inbox,..))))
    }

    /// Ensures the current function or closure frame is effectful and records
    /// [`EffectTag::Conc`] as a direct effect of that frame.
    ///
    /// Emits `E_EFFECT_IN_PURE_FN` if invoked from a pure context, but still
    /// records the concurrency effect so downstream effect reporting stays
    /// consistent.
    ///
    /// # Arguments
    ///
    /// - `span`: Source span of the concurrency expression or method call.
    fn require_concurrency(&mut self, span: Span) {
        if !self.cur_is_effectful() {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                "concurrency requires an effect fn",
                span,
            );
        }
        self.record_direct_effect(EffectTag::Conc);
    }

    /// Type-checks a `spawn` expression and lowers it to a
    /// [`CtorOp::Concurrent`]`(`[`ConcOp::Spawn`]`)` constructor call.
    ///
    /// Supports both fork-join workers (`inbox.is_none()`, message type forced
    /// to `Never`) and mailbox workers (`inbox.is_some()`, message type shared
    /// between the worker's `Inbox<M, ()>` parameter and the returned
    /// `Thread<M, R>` handle). Fallible spawns wrap the returned handle in
    /// `[#Ok(Thread<M, R>) | #SpawnFailed(Str)]`.
    ///
    /// # Arguments
    ///
    /// - `fallible`: Whether the spawn returns a fallible result variant instead of panicking/aborting.
    /// - `inbox`: Optional parameter binding name for the worker's inbox handle.
    /// - `capacity`: Optional mailbox capacity expression, expected to have type `Usize`.
    /// - `body`: Block executed as the lifted effectful worker closure.
    /// - `expected`: Optional contextual type used to guide message and return type inference.
    /// - `span`: Source span covering the entire `spawn` expression.
    ///
    /// # Returns
    ///
    /// A [`TypedExpr`] whose kind is [`TypedExprKind::CtorCall`] carrying the
    /// optional capacity argument followed by the synthesized worker closure.
    ///
    /// # Diagnostics
    ///
    /// - `E_EFFECT_IN_PURE_FN` if the enclosing function or closure is pure.
    /// - `E_NO_MAILBOX` if a fork-join spawn (`inbox.is_none()`) is expected to have a non-`Never` message type.
    /// - Any coercion or type errors arising from `capacity` or `body`.
    pub(super) fn check_spawn(
        &mut self,
        fallible: bool,
        inbox: Option<&Spanned<String>>,
        capacity: Option<&ast::Expr>,
        body: &ast::Block,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        self.require_concurrency(span);
        let mut args = Vec::new();
        if let Some(cap) = capacity {
            let ty = Ty::int(IntKind::Usize);
            let e = self.check_expr(cap, Some(&ty));
            self.coerce_or_error(&e.ty, &ty, cap.span);
            args.push((e, ty));
        }
        // For fallible spawns, unwrap the contextual `#Ok(T)` payload so the
        // inner `Thread<M, R>` still guides message and return inference.
        let mut context = expected.map(|e| self.subst.resolve(e));
        if fallible {
            context = match context {
                Some(Ty::Variant { arms, .. }) => {
                    arms.get("Ok").and_then(|values| values.first().cloned())
                }
                _ => None,
            };
        }
        let (msg, ret) = match context {
            Some(Ty::Handle(HandleKind::Thread, m, r)) => (*m, *r),
            _ => (
                if inbox.is_some() {
                    self.subst.fresh_var()
                } else {
                    Ty::never()
                },
                self.subst.fresh_var(),
            ),
        };
        // Defer defaulting unconstrained mailbox message types until the end of
        // the SCC so senders and match arms elsewhere in the component can unify.
        if inbox.is_some() {
            self.mailbox_defaults.push((msg.clone(), Ty::never()));
        }
        if inbox.is_none() && !self.is_never(&msg) {
            self.diags.error(
                "E_NO_MAILBOX",
                "fork-join workers have message type Never",
                span,
            );
        }
        let params: Vec<_> = inbox
            .into_iter()
            .map(|name| ast::Param {
                name: name.clone(),
                span: name.span,
                is_mut: false,
                ty: None,
            })
            .collect();
        let sig = Ty::Fn {
            params: params
                .iter()
                .map(|_| {
                    Ty::Handle(
                        HandleKind::Inbox,
                        Box::new(msg.clone()),
                        Box::new(Ty::unit()),
                    )
                })
                .collect(),
            ret: Box::new(ret.clone()),
            inout: false,
            effect: self.subst.fresh_effect_row_open(EffectSet::new()),
        };
        let spec = ast::EffectSpec {
            explicit_tags: None,
            span,
        };
        let worker = self.check_closure_expr(Some(&spec), &params, None, body, Some(&sig), span);
        // Record the call edge to the lifted closure so SCC/reachability analyses
        // see the worker body as invoked from this spawn site.
        if let TypedExprKind::MakeClosure { fn_id, .. } = &worker.kind {
            self.record_call_edge(*fn_id, span);
        }
        let actual = worker.ty.clone();
        args.push((worker, actual));
        let thread = Ty::Handle(HandleKind::Thread, Box::new(msg), Box::new(ret));
        let ty = if fallible {
            Ty::ok_err(thread, "SpawnFailed", Some(Ty::str()))
        } else {
            thread
        };
        TypedExpr {
            kind: TypedExprKind::CtorCall {
                op: CtorOp::Concurrent(ConcOp::Spawn {
                    mailbox: inbox.is_some(),
                    fallible,
                }),
                args,
            },
            ty,
            span,
        }
    }

    /// Type-checks a method call on a concurrency handle (`Thread`, `Inbox`, or `Reply`).
    ///
    /// Dispatches the following handle operations to [`ConcOp`]:
    ///
    /// - **`Thread<M, R>`**:
    ///   - `send(M)` -> `[#Ok(()) | #Closed]`
    ///   - `try_send(M)` -> `[#Ok(()) | #Closed | #Full]`
    ///   - `ask((Reply<A, ()>) -> M)` -> `[#Ok(A) | #Closed | #NoReply]`
    ///   - `ask_timeout(U64, (Reply<A, ()>) -> M)` -> `[#Ok(A) | #Closed | #NoReply | #Timeout]`
    ///   - `close()` -> `()`
    ///   - `join()` -> `R`
    ///   - `try_join()` -> `[#Ok(R) | #AlreadyJoined]`
    /// - **`Reply<A, ()>`**:
    ///   - `send(A)` -> `[#Ok(()) | #AlreadyReplied | #CallerGone]` (lowered as [`ConcOp::Reply`])
    /// - **`Inbox<M, ()>`**:
    ///   - `recv()` -> `[#Msg(M) | #Closed]`
    ///   - `try_recv()` -> `[#Msg(M) | #Closed | #Empty]`
    ///   - `recv_timeout(U64)` -> `[#Msg(M) | #Closed | #Timeout]`
    ///
    /// For `ask` and `ask_timeout`, the answer type `A` starts as a fresh
    /// inference variable registered with a `()` default in `mailbox_defaults`,
    /// and any direct effect tags from the request-builder closure are
    /// propagated into the enclosing frame.
    ///
    /// # Arguments
    ///
    /// - `recv`: Already-checked receiver expression.
    /// - `name`: Method name being invoked.
    /// - `type_args`: Explicit type arguments (rejected with `E_TYPE_ARITY` if non-empty).
    /// - `args`: Raw AST call arguments (mutable arguments are rejected).
    /// - `span`: Source span covering the method call.
    ///
    /// # Returns
    ///
    /// `Some(TypedExpr)` lowered to [`TypedExprKind::CtorCall`] with
    /// [`CtorOp::Concurrent`] when `recv` is a concurrency handle and `name` is
    /// a valid operation for it; `None` if `recv` is not a concurrency handle or
    /// the method is unsupported (after emitting `E_INBOX_ESCAPE` for unknown
    /// methods on an `Inbox`).
    ///
    /// # Diagnostics
    ///
    /// - `E_INBOX_ESCAPE` if an inbox receiver is not a local variable or if an
    ///   unsupported method is called on an inbox.
    /// - `E_EFFECT_IN_PURE_FN` if invoked from a pure context.
    /// - `E_TYPE_ARITY` if explicit type arguments are supplied.
    /// - `E_NO_MAILBOX` if `send`, `try_send`, `ask`, or `ask_timeout` is called
    ///   on a fork-join `Thread` whose message type is `Never`.
    /// - Arity, mutability, and argument coercion errors as applicable.
    pub(super) fn concurrent_method(
        &mut self,
        recv: &TypedExpr,
        name: &str,
        type_args: &[ast::TypeArg],
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        use ConcOp::*;
        let mut receiver = self.subst.resolve(&recv.ty);
        // The payload of #Msg(#Request(..., reply)) can be inferred from
        // reply.send before a call to ask has been seen.
        if matches!(receiver, Ty::Var(_)) && name == "send" {
            let reply = Ty::Handle(
                HandleKind::Reply,
                Box::new(self.subst.fresh_var()),
                Box::new(Ty::unit()),
            );
            let _ = self.subst.unify_exact(&receiver, &reply);
            receiver = reply;
        }
        let Ty::Handle(kind, msg, ret) = receiver else {
            return None;
        };
        // Receiving directly on anything other than a local binding means the
        // inbox escaped into a closure, nested worker, or composite expression.
        if kind == HandleKind::Inbox && !matches!(recv.kind, TypedExprKind::Local(..)) {
            self.diags.error(
                "E_INBOX_ESCAPE",
                "a closure or nested worker cannot capture an inbox",
                span,
            );
        }
        let op = match (kind, name) {
            (HandleKind::Thread, "send") => Send,
            (HandleKind::Thread, "try_send") => TrySend,
            (HandleKind::Thread, "ask") => Ask,
            (HandleKind::Thread, "ask_timeout") => AskTimeout,
            (HandleKind::Thread, "close") => Close,
            (HandleKind::Thread, "join") => Join,
            (HandleKind::Thread, "try_join") => TryJoin,
            (HandleKind::Reply, "send") => Reply,
            (HandleKind::Inbox, "recv") => Recv,
            (HandleKind::Inbox, "try_recv") => TryRecv,
            (HandleKind::Inbox, "recv_timeout") => RecvTimeout,
            (HandleKind::Inbox, _) => {
                self.diags.error(
                    "E_INBOX_ESCAPE",
                    "inbox only supports receive operations",
                    span,
                );
                return None;
            }
            _ => return None,
        };
        self.require_concurrency(span);
        self.reject_mut_args(args);
        if !type_args.is_empty() {
            self.diags.error(
                "E_TYPE_ARITY",
                "mailbox operations take no type arguments",
                span,
            );
        }
        if kind == HandleKind::Thread
            && self.is_never(&msg)
            && matches!(op, Send | TrySend | Ask | AskTimeout)
        {
            self.diags
                .error("E_NO_MAILBOX", "this worker has no mailbox", span);
        }
        let mut expected = Vec::new();
        if matches!(op, RecvTimeout | AskTimeout) {
            expected.push(Ty::int(IntKind::U64));
        }
        let ty = match op {
            Send | TrySend | Reply => {
                expected.push(*msg);
                result(
                    "Ok",
                    Ty::unit(),
                    match op {
                        Send => &["Closed"],
                        TrySend => &["Closed", "Full"],
                        _ => &["AlreadyReplied", "CallerGone"],
                    },
                )
            }
            Ask | AskTimeout => {
                let answer = self.subst.fresh_var();
                // Default unanswered ask result types to `()` only after the
                // full SCC has unified all corresponding `reply.send` sites.
                self.mailbox_defaults.push((answer.clone(), Ty::unit()));
                let reply = Ty::Handle(
                    HandleKind::Reply,
                    Box::new(answer.clone()),
                    Box::new(Ty::unit()),
                );
                expected.push(Ty::Fn {
                    params: vec![reply],
                    ret: msg,
                    inout: false,
                    effect: self.subst.fresh_effect_row_open(EffectSet::new()),
                });
                result(
                    "Ok",
                    answer,
                    if op == Ask {
                        &["Closed", "NoReply"]
                    } else {
                        &["Closed", "NoReply", "Timeout"]
                    },
                )
            }
            Join => *ret,
            TryJoin => result("Ok", *ret, &["AlreadyJoined"]),
            Close => Ty::unit(),
            Recv | TryRecv | RecvTimeout => result(
                "Msg",
                *msg,
                match op {
                    Recv => &["Closed"],
                    TryRecv => &["Closed", "Empty"],
                    _ => &["Closed", "Timeout"],
                },
            ),
            Spawn { .. } => unreachable!(),
        };
        self.check_arity(name, args.len(), expected.len(), span);
        let mut values = vec![(recv.clone(), recv.ty.clone())];
        for (arg, t) in args.iter().zip(expected) {
            let value = self.check_expr(&arg.expr, Some(&t));
            self.coerce_or_error(&value.ty, &t, arg.span);
            // The request-builder closure executes synchronously on the caller
            // before sending, so its effects belong to the caller's effect set.
            if let Ty::Fn { effect, .. } = &value.ty
                && matches!(op, Ask | AskTimeout)
            {
                for tag in self.subst.effect_row_info(*effect).0 {
                    self.record_direct_effect(tag);
                }
            }
            values.push((value, t));
        }
        Some(TypedExpr {
            kind: TypedExprKind::CtorCall {
                op: CtorOp::Concurrent(op),
                args: values,
            },
            ty,
            span,
        })
    }
}
