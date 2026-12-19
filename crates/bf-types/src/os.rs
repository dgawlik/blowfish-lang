use super::*;
fn handle(k: HandleKind) -> Ty {
    Ty::Handle(k, Box::new(Ty::unit()), Box::new(Ty::unit()))
}
impl TypeChecker<'_> {
    pub(super) fn os_call(
        &mut self,
        module: &str,
        name: &str,
        receiver: Option<&TypedExpr>,
        args: &[ast::CallArg],
        span: Span,
    ) -> Option<TypedExpr> {
        use HandleKind::*;
        use OsOp::*;
        let s = Ty::str;
        let b = Ty::bytes;
        let u = Ty::unit;
        let n = || Ty::int(IntKind::Usize);
        let ms = || Ty::int(IntKind::U64);
        let strings = || Ty::Vec(Box::new(s()));
        let kind = receiver.and_then(|r| match self.subst.resolve(&r.ty) {
            Ty::Handle(k, ..) => Some(k),
            _ => None,
        });
        let (eff_mod, eff_name) = if module == "__os" {
            if !self.module_names[self.cur_module_id.0 as usize].starts_with("std::") {
                self.diags.error(
                    "E_PRIVATE_ITEM",
                    "`std::__os` is internal to the standard library",
                    span,
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: self.subst.fresh_var(),
                    span,
                });
            }
            match name.split_once('_') {
                Some((m, n)) => (m, n),
                None => return None,
            }
        } else {
            (module, name)
        };
        let (op, params, value) = match (eff_mod, eff_name, kind) {
            ("io", "env_get", _) => (Env, vec![s()], s()),
            ("io", "read_line" | "stdin", _) => (ReadLine, vec![], s()),
            ("io", "print" | "stdout", _) => (Print, vec![s()], u()),
            ("io", "eprint" | "stderr", _) => (Eprint, vec![s()], u()),
            ("fs", "read_text", _) => (ReadText, vec![s()], s()),
            ("fs", "read" | "read_bytes", _) => (ReadBytes, vec![s()], b()),
            ("fs", "write_text", _) => (WriteText, vec![s(), s()], u()),
            ("fs", "append" | "append_text", _) => (AppendText, vec![s(), s()], u()),
            ("fs", "write" | "write_bytes", _) => (WriteBytes, vec![s(), b()], u()),
            ("fs", "open", _) => (Open, vec![s()], handle(File)),
            ("fs", "create", _) => (Create, vec![s()], handle(File)),
            ("fs", "delete" | "remove", _) => (Delete, vec![s()], u()),
            ("fs", "rename", _) => (Rename, vec![s(), s()], u()),
            ("fs", "list" | "read_dir", _) => (List, vec![s()], strings()),
            ("fs", "mkdir" | "create_dir", _) => (Mkdir, vec![s()], u()),
            ("fs", "stat", _) => (Stat, vec![s()], ms()),
            ("fs", "exists", _) => (Exists, vec![s()], Ty::bool()),
            ("net", "dns" | "resolve", _) => (Dns, vec![s()], strings()),
            ("net", "connect" | "tcp_connect", _) => (Connect, vec![s()], handle(TcpStream)),
            ("net", "tls_connect", _) if module == "__os" => {
                (TlsConnect, vec![s(), ms(), b()], handle(TcpStream))
            }
            ("net", "tls_accept", _) if module == "__os" => (
                TlsAccept,
                vec![handle(TcpListener), b(), b()],
                handle(TcpStream),
            ),
            ("net", "bind" | "tcp_bind", _) => (Bind, vec![s()], handle(TcpListener)),
            ("net", "udp_bind", _) => (UdpBind, vec![s()], handle(UdpSocket)),
            ("net", "send_to", _) => (SendTo, vec![handle(UdpSocket), s(), b()], n()),
            ("proc", "spawn", _) => (
                Spawn,
                if args.len() == 1 {
                    vec![s()]
                } else {
                    vec![s(), strings()]
                },
                handle(ChildProcess),
            ),
            ("time", "now" | "now_ms", _) => (Now, vec![], ms()),
            ("time", "monotonic" | "monotonic_ms", _) => (Monotonic, vec![], ms()),
            ("time", "sleep" | "sleep_ms", _) => (Sleep, vec![ms()], u()),
            ("rand", "u64", _) => (Random, vec![], ms()),
            ("rand", "fill" | "bytes", _) => (Fill, vec![n()], b()),
            ("", "accept", Some(TcpListener)) => (Accept, vec![], handle(TcpStream)),
            ("", "local_addr", Some(TcpStream | TcpListener | UdpSocket)) => {
                (LocalAddr, vec![], s())
            }
            ("", "read", Some(File | TcpStream)) => (Read, vec![n()], b()),
            ("", "write", Some(File | TcpStream)) => (Write, vec![b()], u()),
            ("", "set_read_timeout", Some(TcpStream | UdpSocket)) => (Timeout, vec![ms()], u()),
            ("", "send_to", Some(UdpSocket)) => (SendTo, vec![s(), b()], n()),
            ("", "recv_from" | "recv", Some(UdpSocket)) => (RecvFrom, vec![n()], b()),
            ("", "close", Some(File | TcpStream | TcpListener | UdpSocket | ChildProcess)) => {
                (Close, vec![], u())
            }
            ("", "wait", Some(ChildProcess)) => (Wait, vec![], Ty::int(IntKind::I64)),
            ("", "kill", Some(ChildProcess)) => (Kill, vec![], u()),
            _ => return None,
        };
        let tag = match kind {
            Some(File) => EffectTag::Fs,
            Some(ChildProcess) => EffectTag::Proc,
            Some(_) => EffectTag::Net,
            None => EffectTag::from_name(eff_mod)?,
        };
        if !self.cur_is_effectful() {
            self.diags.error(
                "E_EFFECT_IN_PURE_FN",
                format!("{name} requires effect {}", tag.as_str()),
                span,
            )
        }
        self.record_direct_effect(tag);
        self.reject_mut_args(args);
        self.check_arity(name, args.len(), params.len(), span);
        let mut values = Vec::new();
        if let Some(r) = receiver {
            values.push((r.clone(), r.ty.clone()));
        }
        for (a, t) in args.iter().zip(params) {
            let e = self.check_expr(&a.expr, Some(&t));
            self.coerce_or_error(&e.ty, &t, a.span);
            values.push((e, t))
        }
        let ty = if matches!(op, Now | Monotonic | Random | Sleep | Exists) {
            value
        } else {
            let mut arms = BTreeMap::from([
                ("Ok".to_string(), vec![value]),
                ("IoError".to_string(), vec![s()]),
            ]);
            if matches!(
                op,
                Env | ReadText | ReadBytes | Open | Delete | Rename | List | Stat | Spawn
            ) {
                arms.insert("NotFound".into(), vec![]);
            }
            if matches!(
                op,
                Read | RecvFrom | Connect | TlsConnect | TlsAccept | Accept | Write | SendTo
            ) {
                arms.insert("Timeout".into(), vec![]);
            }
            if receiver.is_some() || matches!(op, SendTo | TlsAccept) {
                arms.insert("Closed".into(), vec![]);
            }
            Ty::Variant {
                arms,
                open_var: None,
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::CtorCall {
                op: CtorOp::Os(op),
                args: values,
            },
            ty,
            span,
        })
    }
}

impl TypeChecker<'_> {
    // Lift a first-class standard function to an ordinary capture-free closure.
    // Its body follows the same effect and argument checks as a direct call.
    pub(super) fn os_reference(
        &mut self,
        e: &ast::Expr,
        expected: Option<&Ty>,
    ) -> Option<TypedExpr> {
        let imports = &self.imported_modules[self.cur_module_id.0 as usize];
        let module = |id: &str| -> Option<&str> {
            if self.lookup_any_lexical_readonly(id).is_some() {
                return None;
            }
            let path = imports.get(id)?;
            (path.len() == 2 && path[0] == "std").then(|| path[1].as_str())
        };
        let (m, n) = match &e.kind {
            ast::ExprKind::FieldAccess { receiver, field } => {
                let ast::ExprKind::Ident(id) = &receiver.kind else {
                    return None;
                };
                (module(id)?, field.node.as_str())
            }
            ast::ExprKind::Ident(id) if self.lookup_any_lexical_readonly(id).is_none() => {
                let [std, m, n] = imports.get(id)?.as_slice() else {
                    return None;
                };
                if std != "std" {
                    return None;
                }
                (m.as_str(), n.as_str())
            }
            ast::ExprKind::Path(p) if p.len() == 3 && p[0] == "std" => {
                (p[1].as_str(), p[2].as_str())
            }
            ast::ExprKind::Path(p) if p.len() == 2 => (module(&p[0])?, p[1].as_str()),
            _ => return None,
        };
        if !matches!(m, "io" | "fs" | "net" | "proc" | "rand" | "time") {
            return None;
        }
        // When `std::<m>` is loaded as a real Blowfish `.bf` module, first-class
        // references resolve directly to its compiled Blowfish functions.
        if self.mod_by_name.contains_key(&format!("std::{m}")) {
            return None;
        }
        let count = match (m, n) {
            ("io", "stdin" | "read_line")
            | ("time", "now" | "now_ms" | "monotonic" | "monotonic_ms")
            | ("rand", "u64") => 0,
            (
                "fs",
                "write" | "write_text" | "write_bytes" | "append" | "append_text" | "rename",
            )
            | ("proc", "spawn") => 2,
            ("net", "send_to") => 3,
            _ => 1,
        };
        let span = e.span;
        let mut params = Vec::new();
        let mut args = Vec::new();
        for i in 0..count {
            let name = format!("__arg{i}");
            params.push(ast::Param {
                name: bf_diagnostics::Spanned::new(name.clone(), span),
                ty: None,
                is_mut: false,
                span,
            });
            args.push(ast::CallArg {
                expr: ast::Expr {
                    kind: ast::ExprKind::Ident(name),
                    span,
                },
                span,
                is_mut: false,
            });
        }
        let callee = Box::new(ast::Expr {
            kind: ast::ExprKind::Path(vec!["std".into(), m.into(), n.into()]),
            span,
        });
        let call = ast::Expr {
            span,
            kind: ast::ExprKind::Call {
                callee,
                type_args: vec![],
                args,
            },
        };
        let body = ast::Block {
            stmts: vec![],
            tail_expr: Some(Box::new(call)),
            span,
        };
        let spec = ast::EffectSpec {
            explicit_tags: None,
            span,
        };
        Some(self.check_closure_expr(Some(&spec), &params, None, &body, expected, span))
    }
}
