"""A name used but never defined is a 500 the moment that path runs — and only then.

A cancel-registration block meant for the MySQL path was applied to the PostgreSQL one, where `token`
was not a parameter. The module still imported, the suite still passed, and every PostgreSQL query
raised `NameError: name 'token' is not defined`, which FastAPI reports as "Internal Server Error" — the
user's only clue. This test reads the module's AST and refuses any function that uses a bare name nothing
in scope provides, which is the class of mistake that survives every import-time check.
"""

import ast
import builtins
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKEND = ROOT / "backend"

# Names that appear at module scope and are imported/defined elsewhere at runtime.
MODULE_NAMES = set(dir(builtins)) | {"__file__", "__name__", "__doc__"}


def module_scope_names(tree: ast.Module) -> set[str]:
    """Everything bound at module level, including inside try/if blocks (imports that may be optional)."""
    names = set(MODULE_NAMES)

    def scan(statements):
        for node in statements:
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                names.add(node.name)
                continue  # its body has its own scope
            if isinstance(node, ast.Assign):
                for target in node.targets:
                    for inner in ast.walk(target):
                        if isinstance(inner, ast.Name):
                            names.add(inner.id)
            elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
                names.add(node.target.id)
            elif isinstance(node, (ast.Import, ast.ImportFrom)):
                for alias in node.names:
                    names.add(alias.asname or alias.name.split(".")[0])
            elif isinstance(node, ast.Try):
                scan(node.body)
                for handler in node.handlers:
                    scan(handler.body)
                scan(node.orelse)
                scan(node.finalbody)
            elif isinstance(node, (ast.If, ast.For, ast.While, ast.With)):
                scan(node.body)
                scan(getattr(node, "orelse", []) or [])

    scan(tree.body)
    return names


class ScopeChecker(ast.NodeVisitor):
    """Walks a module the way Python binds names: each function sees its own locals plus globals."""

    def __init__(self, module_names):
        self.module_names = module_names
        self.problems = []
        self.scopes = [set(module_names)]

    def bound_here(self, node) -> set[str]:
        """Everything this function binds anywhere in its own body (params, assignments, with-as, except)."""
        names = set()
        args = node.args
        for arg in [*args.posonlyargs, *args.args, *args.kwonlyargs]:
            names.add(arg.arg)
        if args.vararg:
            names.add(args.vararg.arg)
        if args.kwarg:
            names.add(args.kwarg.arg)
        for inner in ast.walk(node):
            if isinstance(inner, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)) and inner is not node:
                names.add(inner.name)
                continue
            if isinstance(inner, ast.Name) and isinstance(inner.ctx, (ast.Store, ast.Del)):
                names.add(inner.id)
            elif isinstance(inner, (ast.Import, ast.ImportFrom)):
                for alias in inner.names:
                    names.add(alias.asname or alias.name.split(".")[0])
            elif isinstance(inner, ast.ExceptHandler) and inner.name:
                names.add(inner.name)
            elif isinstance(inner, ast.withitem) and isinstance(inner.optional_vars, ast.Name):
                names.add(inner.optional_vars.id)
        return names

    def visit_FunctionDef(self, node):
        scope = self.scopes[-1] | self.bound_here(node)
        self.scopes.append(scope)
        for child in node.body:
            self.visit(child)
        self.scopes.pop()

    visit_AsyncFunctionDef = visit_FunctionDef

    def visit_Lambda(self, node):
        args = node.args
        extra = {arg.arg for arg in [*args.posonlyargs, *args.args, *args.kwonlyargs]}
        self.scopes.append(self.scopes[-1] | extra)
        self.visit(node.body)
        self.scopes.pop()

    def _visit_comprehension(self, node, elements):
        extra = set()
        for generator in node.generators:
            for inner in ast.walk(generator.target):
                if isinstance(inner, ast.Name):
                    extra.add(inner.id)
        self.scopes.append(self.scopes[-1] | extra)
        for generator in node.generators:
            self.visit(generator.iter)
            self.visit(generator.target)
            for condition in generator.ifs:
                self.visit(condition)
        for element in elements:
            self.visit(element)
        self.scopes.pop()

    def visit_ListComp(self, node):
        self._visit_comprehension(node, [node.elt])

    visit_SetComp = visit_ListComp
    visit_GeneratorExp = visit_ListComp

    def visit_DictComp(self, node):
        self._visit_comprehension(node, [node.key, node.value])

    def visit_Name(self, node):
        if isinstance(node.ctx, ast.Load) and node.id not in self.scopes[-1]:
            self.problems.append(f"line {node.lineno}: reads undefined '{node.id}'")
        self.generic_visit(node)


def undefined_reads(path: Path) -> list[str]:
    tree = ast.parse(path.read_text(encoding="utf-8"))
    checker = ScopeChecker(module_scope_names(tree))
    for node in tree.body:
        checker.visit(node)
    return [f"{path.name}:{problem}" for problem in checker.problems]


class UndefinedNameTest(unittest.TestCase):
    def test_no_function_reads_a_name_it_does_not_have(self):
        problems = []
        for path in sorted(BACKEND.glob("*.py")):
            problems.extend(undefined_reads(path))
        self.assertEqual(problems, [], "\n".join(problems[:10]))

    def test_the_guard_would_catch_the_original_mistake(self):
        """Sanity: the checker must fail on the exact shape that shipped, and pass on the fix."""
        broken = ast.parse("def f(conn):\n    if token:\n        return conn\n")
        checker = ScopeChecker(module_scope_names(broken))
        for node in broken.body:
            checker.visit(node)
        self.assertTrue(any("token" in problem for problem in checker.problems))

        fixed = ast.parse("def f(conn, token=''):\n    if token:\n        return conn\n")
        checker = ScopeChecker(module_scope_names(fixed))
        for node in fixed.body:
            checker.visit(node)
        self.assertEqual(checker.problems, [])


class PostgresPathTest(unittest.TestCase):
    """The repaired path, exercised without a server: the pool is stubbed."""

    def test_pg_native_exec_accepts_a_token_and_registers_a_cancel(self):
        sys.path.insert(0, str(BACKEND))
        import dbdesk_api as api
        import cancellation

        class FakeCursor:
            description = None

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def execute(self, *args, **kwargs):
                return None

            def fetchall(self):
                return []

        class FakeConn:
            cancelled = 0

            def cursor(self):
                return FakeCursor()

            def cancel(self):
                FakeConn.cancelled += 1

        entry = {"conn": FakeConn(), "lock": __import__("threading").Lock()}
        original_pool_get = api._pool_get
        api._pool_get = lambda key, factory: entry  # type: ignore[assignment]
        try:
            api._pg_native_exec({"id": "x", "kind": "postgres"}, "select 1", token="pgok123456")
            self.assertIn("pgok123456", cancellation.running())
            cancellation.cancel("pgok123456")
            self.assertEqual(FakeConn.cancelled, 1, "cancelling should reach the psycopg connection")
        finally:
            api._pool_get = original_pool_get  # type: ignore[assignment]


class ErrorSurfaceTest(unittest.TestCase):
    """An unexpected failure must name itself in the UI, not answer "Internal Server Error"."""

    def test_the_app_has_a_handler_that_reports_the_exception(self):
        source = (BACKEND / "app.py").read_text(encoding="utf-8")
        self.assertIn("@app.exception_handler(Exception)", source)
        self.assertIn('"detail": f"{type(exc).__name__}: {exc}"', source)
        self.assertIn("traceback.print_exception", source, "the stack belongs in the log, not the UI")

    def test_the_ui_shows_the_detail_it_is_given(self):
        plugin = (ROOT / "ui" / "src" / "plugin.js").read_text(encoding="utf-8")
        self.assertIn("function errText(error)", plugin)
        self.assertIn("parsed.detail", plugin, "the API's detail is the message the user needs")


if __name__ == "__main__":
    unittest.main()
