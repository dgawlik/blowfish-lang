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
pub fn field_names[T]() -> Array[Str]
/// List canonical variant tag names (without `#`).
pub fn tag_names[T]() -> Array[Str]
/// Inspect a record field.
pub fn field_info[T](field: Str) -> Meta?
/// Inspect a module.
pub fn module_info() -> Meta

/// Dispatch statically on the concrete shape of `T`.
pub fn dispatch[T](input, handlers)
/// Map transparent record fields into an `Array[R]`.
pub fn map_fields[R](record, visitor) -> Array[R]
/// Build a transparent record by invoking `visitor` for each field.
pub fn build_fields[T](source, visitor) -> T
