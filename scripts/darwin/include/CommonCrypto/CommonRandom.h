#pragma once
#include <stddef.h>

// Provided by macOS libSystem. Keep the system entropy source intact.
extern int CCRandomGenerateBytes(void *bytes, size_t count);
