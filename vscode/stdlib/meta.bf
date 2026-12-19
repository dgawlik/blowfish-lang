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
/// Count fields in a structural record at compile time.
pub fn field_count[T]() -> usize
/// List structural field names in canonical layout order.
pub fn field_names[T]() -> Vec[Str]
/// Inspect a record field.
pub fn field_info[T](field: Str) -> Meta?
/// Inspect a module.
pub fn module_info() -> Meta

/// Generate a codec's to_value body using helpers defined in its module.
pub fn project[Wire](value) -> [#Ok(Wire) | #Error(Str)]
/// Generate a codec's from_value body, preserving its declared error tag.
pub fn construct[T](value) -> [#Ok(T) | #Error(Str)]
