//! Runtime type and documentation metadata.
pub type Meta = { name: Str, module: Str, type_name: Str, kind: Kind, doc: Str? }
/// Look up metadata about a declaration or value.
pub fn info(value) -> Meta
/// Get the short name.
pub fn name(value) -> Str
/// Get the canonical type name.
pub fn type_name(value) -> Str
/// Read documentation attached to the declaration.
pub fn doc(value) -> Str?
/// Inspect a record field.
pub fn field_info[T](field: Str) -> Meta?
/// Inspect a module.
pub fn module_info() -> Meta
