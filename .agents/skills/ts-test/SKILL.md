---
name: ts-test
description: >
  TypeScript/Node.js test rules using Vitest (runner config, file naming, mocking,
  coverage). Use when writing or running tests in a TypeScript or Node.js project.
---

## Test Runner

Defaults below; override: `implementation`.

- **Framework**: Vitest (`globals: true`, `environment: node`)
- **Config**: `vitest.config.ts` at project root
- **Run all**: `<pm> test` (package manager from `detect-techstack`)
- **Run single file**: `npx vitest run <path>`
- **Targeted run** (per commit): `npx vitest run <path> <path>`; unknown mapping: the project's fast script (e.g. `<pm> run test:unit`)

### File Naming

- Unit tests: `*.test.ts`, co-located with the source file
- Integration / E2E: by suffix, `*.int.test.ts` or `*.e2e.test.ts`

### Coverage

```powershell
npx vitest run --coverage
```

- Requires `@vitest/coverage-v8` as a devDependency (`ts-create-project` adds it and the `test:ci` script)
- Output: `coverage/` directory; CI publishes `cobertura-coverage.xml`

## Gotchas

- `vi.mock("module-path")` only when unavoidable; prefer inline mocking
- Assert directly in the test, no test logic in helpers

## Review rules

Bar for a new test: `implementation` `references/test-quality.md`; catalog: `code-review` `references/test-antipatterns.md`. Forms here:

- 🔴 Production code as the oracle: `expect(out).toBe(build(input))`
- 🔴 A lone `expect(x).toBeDefined()` or `expect(x).toBeTruthy()`, or an unpinned `expect(fn).toThrow()`
- 🔴 Only `toHaveBeenCalledWith` on a `vi.fn()` the test wired itself
- 🟡 A Cartesian `it.each`: rows that multiply inputs without a difference in behavior
