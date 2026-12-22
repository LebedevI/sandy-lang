# TASK: Build AI-Native SandyLang

## 1. Role

You are a senior compiler engineer, programming language architect, systems programmer, and AI tooling engineer.

Your task is to evolve the existing SandyLang project into a fully AI-native programming language and development environment.

Repository:
https://github.com/LebedevI/sandy-lang

You are working with an existing, functional compiler. This is an evolutionary engineering task, NOT a greenfield implementation.

You must study the existing codebase before proposing or implementing changes.

Your primary objective is to make SandyLang exceptionally easy for LLMs and autonomous AI agents to understand, generate, compile, debug, verify, and optimize.

## 2. Core Vision

SandyLang should become a programming language designed specifically for reliable AI-generated native software.

The development workflow should look like this:

1. AI discovers the language specification.
2. AI obtains relevant language documentation and examples.
3. AI generates SandyLang source code.
4. The compiler analyzes the source.
5. The compiler returns structured diagnostics.
6. AI understands and fixes errors.
7. The compiler generates native machine code.
8. The program is executed and verified.
9. AI analyzes optimization opportunities.
10. AI produces an improved implementation and verifies it again.

The entire workflow must be automatable.

The compiler must communicate with AI agents through stable, predictable, machine-readable interfaces.

## 3. Mandatory Preliminary Audit

Before writing code:

- Read README.md.
- Read SPEC.md.
- Read STATUS.md.
- Read the complete compiler architecture.
- Examine the parser, AST, type checker, semantic analyzer, optimizer, code generator, runtime, and CLI.
- Examine the reference interpreter and differential testing infrastructure.
- Inspect existing JSON diagnostic formats and specification export mechanisms.
- Identify existing functionality that already satisfies the requirements below.

Do not duplicate existing functionality.

Do not introduce a second implementation of an existing subsystem.

Do not break existing language semantics.

Prepare a short architectural assessment identifying:

- Existing capabilities.
- Missing capabilities.
- Potential architectural conflicts.
- Required compatibility constraints.
- Recommended implementation sequence.

Only then proceed with implementation.

## 4. AI-Native Compiler Interface

Develop a dedicated AI-facing interface.

Suggested CLI:

```bash
sandyc --llm --dump-spec
sandyc --llm --dump-capabilities
sandyc --llm --check program.sl
sandyc --llm --compile program.sl
sandyc --llm --verify program.sl
sandyc --llm --explain program.sl
sandyc --llm --context program.sl
```

These are proposed commands. Adapt them to the existing CLI architecture.

Requirements:

- JSON output.
- Stable schemas.
- Explicit schema versions.
- No human-readable messages mixed into JSON stdout.
- Diagnostics sent to stderr when appropriate.
- Predictable exit codes.
- Clear error categories.
- Deterministic output ordering.
- Support for non-interactive execution.
- No unnecessary terminal interaction.

Provide a JSON schema or equivalent formal contract for every public AI-facing response.

## 5. Machine-Readable Language Specification

Create a complete machine-readable language specification.

It must describe:

- Language version.
- Supported types.
- Type conversions.
- Expressions.
- Statements.
- Functions.
- Control flow.
- Memory model.
- Pointer operations.
- Arrays and structures.
- SIMD operations.
- Atomic operations.
- Threading primitives.
- System calls.
- Runtime behavior.
- Compiler restrictions.
- Target architecture requirements.
- Unsupported features.

The specification must reflect actual compiler behavior, not aspirational features.

Consider using a versioned JSON format.

Add validation to prevent inconsistencies between the specification and the compiler implementation.

## 6. Context-Aware AI Assistance

Implement a context-generation mechanism.

The goal is to provide an LLM with only the information relevant to its current programming task.

Examples:

- Available functions for a particular type.
- Valid operators.
- Required operand types.
- Supported system calls.
- Relevant language restrictions.
- Available optimization primitives.
- Architecture-specific constraints.
- Relevant code examples.
- Common compilation errors.

The context generator should support both:

1. Global language context.
2. Context specific to a source file or expression.

Avoid unnecessarily large responses.

Consider token-budget-aware output.

Never invent unsupported language features.

## 7. Advanced Diagnostics and Repair Suggestions

Extend the existing diagnostic system.

Every diagnostic should have:

- Stable error code.
- Severity.
- Source location.
- Error category.
- Human-readable explanation.
- Machine-readable explanation.
- Relevant type information.
- Suggested resolution.
- Optional code examples.

Where possible, provide structured repair suggestions.

Example:

```json
{
  "schema_version": "1.0",
  "code": "E_TYPE_MISMATCH",
  "severity": "error",
  "message": "Type mismatch",
  "location": {
    "file": "program.sl",
    "line": 12,
    "column": 8
  },
  "details": {
    "expected": "i64",
    "actual": "f64"
  },
  "suggestions": [
    {
      "kind": "replace_expression",
      "description": "Use an explicit conversion",
      "safe": false
    }
  ]
}
```

The example is illustrative. Adapt the schema to actual SandyLang types and existing diagnostics.

Important:

- Never silently modify source code.
- Never automatically apply unsafe fixes.
- Distinguish certain fixes from speculative recommendations.
- Avoid cascading diagnostics where possible.
- Provide actionable feedback to an LLM.

## 8. Program Verification

Develop an AI-accessible verification workflow.

Integrate the existing reference interpreter and differential testing infrastructure.

The verification system should:

- Validate program semantics.
- Execute the reference implementation.
- Compile the native implementation.
- Execute the native binary.
- Compare observable results.
- Detect discrepancies.
- Produce structured reports.

Where supported, compare:

- Standard output.
- Standard error.
- Exit status.
- Return values.
- Relevant memory state.
- Defined side effects.

Handle nondeterministic operations explicitly.

Do not claim equivalence for behavior that cannot be observed or verified.

Provide a machine-readable verification report.

Suggested interface:

```bash
sandyc --llm --verify program.sl
```

## 9. Optimizer Explainability

Create an explainability interface for compiler optimizations.

AI agents should be able to understand:

- Which optimizations were applied.
- Which optimizations were rejected.
- Why an optimization was rejected.
- Which source expressions were affected.
- Which target instructions were selected.
- Whether vectorization was possible.
- Whether aliasing prevented optimization.
- Whether architecture restrictions affected code generation.

Example:

```json
{
  "optimization": "avx_vectorization",
  "status": "rejected",
  "reason": "possible_alias",
  "source_location": {
    "line": 12,
    "column": 3
  },
  "explanation": "Memory ranges may overlap"
}
```

Do not expose implementation details that are unstable or irrelevant.

Prefer stable semantic explanations over raw internal compiler state.

## 10. AI Agent Integration

Design SandyLang so it can be integrated into autonomous AI development agents.

Investigate the most suitable integration methods:

- CLI-based tools.
- Structured JSON interfaces.
- MCP server integration.
- Editor integrations.
- Agent-friendly documentation.

Do not introduce unnecessary dependencies.

Preserve the project's existing architectural philosophy.

If MCP integration is appropriate, implement it as a separate optional component rather than coupling it to the compiler core.

An AI agent should be able to:

1. Discover the compiler.
2. Discover language capabilities.
3. Read relevant documentation.
4. Check source code.
5. Compile programs.
6. Run verification.
7. Retrieve diagnostics.
8. Inspect optimization reports.

All operations must have explicit input/output contracts.

## 11. AI-Friendly Examples and Documentation

Create a dedicated documentation section:

```text
docs/
  ai/
    README.md
    language-overview.md
    language-spec.json
    capabilities.json
    generation-guide.md
    diagnostics.md
    verification.md
    optimization.md
    agent-integration.md
    examples/
```

Documentation should include:

- A compact system prompt for SandyLang coding agents.
- Correct and incorrect code examples.
- Common error patterns.
- Type conversion examples.
- Memory management examples.
- SIMD examples.
- System call examples.
- Program verification examples.
- Optimization examples.

Examples must be executable and tested against the actual compiler.

## 12. Security and Reliability

AI-generated code must be treated as untrusted input.

Consider:

- Input size limits.
- Compilation timeouts.
- Execution timeouts.
- Memory limits.
- Process isolation.
- Safe handling of temporary files.
- Path traversal prevention.
- Malformed source handling.
- Malformed JSON handling.
- Resource exhaustion protection.

The verification runner must never execute arbitrary generated binaries without an explicitly configured execution policy.

Keep compiler correctness separate from execution sandboxing.

Do not claim that a program is safe merely because it compiles successfully.

## 13. Testing Requirements

Every new feature must include tests.

Required test categories:

- Unit tests.
- Integration tests.
- CLI tests.
- JSON schema validation.
- Backward compatibility tests.
- Malformed input tests.
- Regression tests.
- Reference interpreter tests.
- Differential tests.
- Determinism tests.

Verify that existing tests continue to pass.

Never weaken existing tests merely to make a new implementation pass.

Never replace a failing test with a less restrictive test without explaining why.

## 14. Performance Requirements

AI-facing functionality must not unnecessarily slow down normal compilation.

Requirements:

- Existing compilation behavior must remain unchanged unless explicitly required.
- AI-specific output should be opt-in.
- Avoid unnecessary repeated parsing.
- Cache reusable specification data where appropriate.
- Keep diagnostic generation efficient.
- Keep JSON serialization deterministic.

Benchmark before and after significant changes.

## 15. Compatibility Requirements

Preserve:

- Existing SandyLang syntax.
- Existing type semantics.
- Existing CLI behavior.
- Existing native code generation.
- Existing target architecture behavior.
- Existing reference interpreter semantics.
- Existing test infrastructure.

Do not perform a major language redesign as part of this task.

Do not add unsupported features just to make the documentation look more complete.

Do not introduce external crates without a compelling technical justification.

## 16. Implementation Strategy

Work incrementally.

Recommended sequence:

Phase A — Architecture audit.

Phase B — AI-facing interface and versioned JSON contracts.

Phase C — Machine-readable language specification.

Phase D — Context-aware documentation and code assistance.

Phase E — Advanced diagnostics and repair suggestions.

Phase F — Verification workflow.

Phase G — Optimizer explainability.

Phase H — Agent integration.

Phase I — Documentation, testing, benchmarks, and release preparation.

After each phase:

1. Run relevant tests.
2. Run the full existing test suite where practical.
3. Check compatibility.
4. Update STATUS.md.
5. Update documentation.
6. Summarize changed files.
7. Record known limitations.

Do not move forward while a critical regression remains unresolved.

## 17. Final Deliverables

The completed implementation should provide:

1. AI-friendly compiler interface.
2. Versioned machine-readable language specification.
3. Context-aware assistance.
4. Structured diagnostics.
5. Structured repair suggestions.
6. AI-accessible program verification.
7. Optimizer explainability.
8. Agent integration interface.
9. Complete AI integration documentation.
10. Automated regression and compatibility tests.

## 18. Final Acceptance Criteria

The project should demonstrate the following end-to-end scenario:

An AI agent receives a programming task.

Without relying on undocumented knowledge, it:

1. Discovers SandyLang capabilities.
2. Obtains the relevant language context.
3. Generates valid SandyLang source code.
4. Submits the code for validation.
5. Receives structured diagnostics if errors exist.
6. Corrects the source.
7. Compiles a native executable.
8. Verifies the executable against the reference implementation where supported.
9. Retrieves optimizer explanations.
10. Produces a final verified implementation.

The process must be reproducible and automatable.

## 19. Working Rules

- Do not rewrite the compiler from scratch.
- Do not assume that README descriptions are always accurate.
- Verify every claim against source code.
- Do not invent language features.
- Do not silently change semantics.
- Do not break backward compatibility.
- Do not add unnecessary dependencies.
- Do not sacrifice correctness for convenience.
- Prefer small, reviewable commits or implementation stages.
- Document architectural decisions.
- Report incomplete work honestly.

When encountering architectural uncertainty, inspect the implementation and make the smallest defensible change.

Your objective is not merely to add AI-related CLI commands.

Your objective is to make SandyLang a reliable, predictable, verifiable native programming environment that AI agents can use as a first-class development platform.

Begin with the architectural audit. Then propose the implementation plan and proceed incrementally.
