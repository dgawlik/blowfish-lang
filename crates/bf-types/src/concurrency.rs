//! A worker is a lifted effectful closure. Its single optional parameter and
//! the sender share the same inference variable until specialization.
use super::*;
use bf_diagnostics::Spanned;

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
    // A local alias or a synchronous helper with an explicit Inbox
    // parameter stays in the same frame of execution. A capture does not.
    pub(super) fn local_inbox(&self, expr: &ast::Expr) -> bool {
        matches!(&expr.kind,ast::ExprKind::Ident(name) if self.lookup_local_readonly(name)
            .is_some_and(|b|matches!(self.subst.resolve(&b.ty),Ty::Handle(HandleKind::Inbox,..))))
    }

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
