

# Blowfish Repository Rules 

This repository is for Blowfish language. Closest match is Rust programming language with several key distinctions:

- Perceus Reference Counting instead of Rust's ownership
- inspired by Koka, but with effects inferred from the body -> single keyword effects in method body, without it function is pure
- written in Rust
- easy for LLM to generate
    - flat operators
    - minimal grammar
    - orthogonal and minimal set of primitives
- uses Cranelift
- custom IR with Preceus RC
- Hindley-Milner type inference
- slightly higher-level and easier to use than rust, with full Rust FFI compatibility
- immutable by default with opt in `mut`
- encapsulation via Interfaces
- no rust enums, algebraic datatypes
- static typing row polymorphism

## Rules for generating code

0. Before implementing spec generate full plan with tasks how it will be implemented.
1. Work in evolutional, concentric manner (sprints), starting with the core and adding more functionality.
2. Maintain parity between generated code and documentation in comments
    - major and semi-major decisions, algorithms should be covered
    - don't generate comments for obvious, easy to infer things
3. After finished sprint implement documented tests and run them
4. After sprint summarize progress and ask for feedback
5. Stress test for gaps in logic and underspecification
6. Make sure the code is descriptive and properly formatted and human readable

## Rules for writing spec 

1. Work in iterative manner in a loop user writes -> ai asks questions -> user responds -> ai extends spec -> user provides feedback -> ai corrects -> user starts new round

2. When discussing syntax generate samples how it would look like

3. Consider and tell user all implications of taken paths

4. Hypothesise and present alternatives

5. Alongside spec write examples in code or anything else

6. Stress test for underspecification, conflicts and corner cases

## Commandline use

You are working in Windows machine with Powershell cmd. Don't format commands like bash.

## Blowfish code generation

Use [Language Reference](./LANGUAGE.md) for guidance on how to write correct Blowfish code. 

When implementing use this rules:

- prefer declaring Interfaces and implementing them
- for types that have special meaning for module use Nominal types 
- prefer UFCS over pure methods 
- use already implemented primitives from [standard library](./STDLIB.md)
- don't check grammar in sources, you have it [here](./Blowfish.ebnf)





