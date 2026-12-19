"""Structural, host-independent checks for local test skips.

Rust's literals/comments are masked by the existing source reader. Balanced
delimiters identify functions, branches and closures; returns belong to their
function, never to an enclosing test across a closure boundary. This is a
participation audit, not a Rust type checker. Compilation owns invalid syntax.
"""
from __future__ import annotations

import ast
import re

import python_source

POLICY = "config/test-capabilities.json"


def owned_source(path):
    """The root inventory contains neither vendor code nor external owners."""
    return not path.startswith("app-repositories/") and "third-party" not in path.split("/")


def rust_findings(data, parent_helpers=(), *, masked=None):
    """`masked` is the file's text as `check_identity.mask_rust` blanks it,
    when the caller has it already."""
    import check_identity

    source = data.decode()
    if masked is None:
        masked, _ = check_identity.mask_rust(source)
    if not re.search(r"#\[\s*(?:(?:\w+::)?test\s*\]|cfg\(\s*test\s*\))", masked):
        return []
    tokens = list(re.finditer(r"\w+|=>|->|::|&&|\|\||[^\s]", masked))
    words = [token[0] for token in tokens]
    pairs, stack = {}, []
    for i, word in enumerate(words):
        if word in ("{", "(", "["):
            stack.append(i)
        elif word in ("}", ")", "]") and stack:
            opening = stack.pop()
            if words[opening] == {"}": "{", ")": "(", "]": "["}[word]:
                pairs[opening] = i
    functions = []
    test_cases, test_owned, public = set(), set(), set()
    test_modules = []
    for attribute in re.finditer(r"#\[\s*cfg\(\s*test\s*\)\s*\]\s*(?:pub\s+)?mod\s+\w+\s*\{", masked):
        opening = attribute.end() - 1
        closing = check_identity._matching_brace(masked, opening)
        test_modules.append((opening, closing))
    for i, word in enumerate(words[:-1]):
        if word != "fn":
            continue
        # Stop at a declaration's semicolon; trait signatures have no body.
        start = i + 2
        while start < len(words) and words[start] not in ("{", ";"):
            start = pairs.get(start, start) + 1
        if start not in pairs or words[start] != "{":
            continue
        prefix = masked[max(0, tokens[i].start() - 1024):tokens[i].start()]
        prefix = re.split(r"[;}\{]", prefix)[-1]
        test = bool(re.search(r"#\[\s*(?:\w+::)?test\s*\]", prefix))
        if test:
            test_cases.add(len(functions))
        owned = test or bool(re.search(r"#\[\s*cfg\(\s*test\s*\)\s*\]", prefix)) or any(a < tokens[i].start() < b for a, b in test_modules)
        if owned:
            test_owned.add(len(functions))
        elif re.search(r"\bpub\b", prefix):
            public.add(len(functions))
        test |= owned and "self" not in words[i:start]
        functions.append((words[i + 1], i, start, pairs[start], test))

    # Follow unqualified free helper calls. Methods/qualified API calls invoke
    # the code under test. A free function also reached by production is code
    # under test too, rather than an optional test-setup helper.
    by_name = {}
    for i, (name, start, begin, _, _) in enumerate(functions):
        if "self" not in words[start:begin] and name not in parent_helpers:
            by_name.setdefault(name, set()).add(i)
    calls = [{words[j] for j in range(begin + 1, end - 1)
              if words[j + 1] == "(" and words[j - 1] not in (".", "::", "fn")}
             for _, _, begin, end, _ in functions]
    edges = [set().union(*(by_name.get(name, set()) for name in names)) if names else set() for names in calls]

    def reachable(roots):
        reached, pending = set(roots), list(roots)
        while pending:
            for child in edges[pending.pop()] - reached:
                reached.add(child)
                pending.append(child)
        return reached

    selected = {i for i, (name, _, _, _, test) in enumerate(functions)
                if test and name not in parent_helpers}
    candidates = reachable(selected)
    production = reachable((set(range(len(functions))) - candidates - test_owned) | public)
    selected |= candidates - production

    findings = []
    for index in sorted(selected):
        name, declaration, begin, end, _ = functions[index]
        is_test = index in test_cases
        arguments_begin = next((j for j in range(declaration + 2, begin) if words[j] == "("), begin)
        arguments = words[arguments_begin:pairs.get(arguments_begin, arguments_begin) + 1]
        # Test oracle algorithms may return early on their input geometry or
        # event type. Setup helpers accepting optional values or a test callback
        # must still be checked: an early exit can prevent that callback running.
        inputs = {arguments[j - 1] for j in range(1, len(arguments)) if arguments[j] in (":", "in")}
        if set(arguments) & {"Fn", "FnMut", "FnOnce", "Option", "Result"}:
            inputs.clear()
        for j in range(begin + 1, end):
            if words[j] != "let":
                continue
            cursor = j + 1
            while cursor < end and words[cursor] not in ("=", ";"):
                cursor = pairs.get(cursor, cursor) + 1
            pattern = words[j + 1:cursor]
            finish = cursor + 1
            while finish < end and words[finish] not in (";", "else"):
                finish = pairs.get(finish, finish) + 1
            expression = words[cursor + 1:finish]
            constructed = any(expression[k:k + 2] == ["::", "new"] and expression[k - 1][:1].isupper()
                              for k in range(1, len(expression) - 1))
            if constructed and inputs.intersection(expression) or any(
                    expression[k] in inputs and expression[k + 1] == "." for k in range(len(expression) - 1)):
                inputs.update(pattern)
        nested = [(a, b) for _, _, a, b, _ in functions if begin < a < b < end]
        # Closures and async blocks return to their own invocation.
        for j in range(begin + 1, end):
            # Expression closures may have an if or match as their body.
            # Jump balanced groups when locating their expression boundary.
            if words[j] in ("|", "||") and words[j - 1] in ("=", "(", ",", "=>", "move", "async", "{"):
                cursor = j + 1
                if words[j] == "|":
                    while cursor < end and words[cursor] != "|":
                        cursor += 1
                    cursor += 1
                while cursor < end and words[cursor] not in (";", ",", ")", "}"):
                    cursor = pairs.get(cursor, cursor) + 1
                nested.append((j - 1, cursor))
            if words[j] != "{" or j not in pairs:
                continue
            previous = words[j - 1]
            cursor = j - 1
            while cursor > begin and words[cursor] not in (";", "{", "}", "=>", "=", ","):
                cursor -= 1
            header = words[cursor + 1:j]
            if previous in ("|", "||", "async") or "async" in header or ("|" in header and "->" in header):
                nested.append((j, pairs[j]))
        for j in range(begin + 1, end):
            if any(a < j < b for a, b in nested):
                continue
            if words[j] == "return":
                cursor = j + 1
                expression = []
                while cursor < end and words[cursor] not in (";", "}", ","):
                    closing = pairs.get(cursor, cursor)
                    expression.extend(words[cursor:closing + 1])
                    cursor = closing + 1
                if expression not in ([], ["(", ")"], ["Ok", "(", "(", ")", ")"]):
                    continue  # Ordinary helper values are not successful test exits.
                containers = [a for a, b in pairs.items() if words[a] == "{" and begin < a < j < b <= end]
                if not containers:
                    continue  # A function's final return proves no optional setup.
                opening = max(containers)
                cursor = opening - 1
                while cursor > begin and words[cursor] not in (";", "{", "}"):
                    cursor -= 1
                header = words[cursor + 1:opening]
                branch = words[opening + 1:j]
                if "=>" in branch:
                    # A preceding match arm's assertions prove nothing about
                    # the arm returning success without optional setup.
                    branch = branch[len(branch) - 1 - branch[::-1].index("=>") + 1:]
                # Parent-owned re-execution reports the child's verdict. It is
                # deliberately not an environmental availability decision.
                if set(header) & {"isolated_test", "isolated_test_on_a_volume", "outside_seeddesk_test", "seal_test",
                                    "isolated_slot_test"}:
                    continue
                if "run_sealed" in branch or "is_sealed" in header:
                    continue
                if any(word.startswith("assert") or word in ("panic", "expect", "ensure") for word in branch):
                    continue
                if is_test and "current_exe" in words[begin:end] and any(word.startswith("assert") for word in words[begin + 1:opening]):
                    continue  # A re-executed child already proved its assertions.
                if not is_test or "in" in arguments:
                    headers = []
                    loops = []
                    for container in containers:
                        start = container - 1
                        while start > begin and words[start] not in (";", "{", "}"):
                            start -= 1
                        context = words[start + 1:container]
                        headers.extend(context)
                        if set(context) & {"loop", "while", "for"}:
                            loops.append(container)
                    if any(word in inputs and (k == 0 or headers[k - 1] not in ("(", ",")
                                               or k > 1 and headers[k - 2] in ("if", "while", "match"))
                           for k, word in enumerate(headers)):
                        continue
                    if "OnceLock" in words[begin:end] and "is_some" in header:
                        continue  # A cached fixture already satisfies setup.
                    if loops and any(word.startswith("assert") or word in ("panic", "ensure")
                                     for word in words[j + 1:end]):
                        continue  # Completion of a wait whose failure is asserted.
                offset = tokens[j].start()
                line = source.count("\n", 0, offset) + 1
                findings.append(f"line {line}: silent optional-setup return in {name} bypasses {POLICY}")
            elif words[j] == "eprintln" and j + 2 < end and words[j + 1:j + 3] == ["!", "("]:
                closing = pairs.get(j + 2, j + 2)
                diagnostic = source[tokens[j + 2].end():tokens[closing].start()]
                if re.search(r"skipp(?:ing|ed)|oracle unavailable|workload unavailable", diagnostic):
                    line = source.count("\n", 0, tokens[j].start()) + 1
                    findings.append(f"line {line}: local skip diagnostic bypasses {POLICY}")
        body = source[tokens[begin].end():tokens[end].start()]
        for match in re.finditer(r'(?:fs::read(?:_to_string)?|requirements_at|read_os_release_at)\(\s*(?:Path::new\(\s*)?"/(?:etc|usr/lib)/os-release"', body):
            offset = tokens[begin].end() + match.start()
            if not masked[offset].isspace():
                findings.append(f"line {source.count(chr(10), 0, offset) + 1}: tests must inject an os-release identity")
    return list(dict.fromkeys(findings))


def _plain_text(data):
    """The text `ast.parse` reads from `data`, when it reads it as the UTF-8
    `data` holds: no byte-order mark and no coding declaration to read it
    otherwise. Then the text parses into the very tree the bytes do, and the
    rules reading the same file share one parse (`python_source`)."""
    if data.startswith(b"\xef\xbb\xbf") or b"coding" in b"\n".join(data.split(b"\n", 2)[:2]):
        return None
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return None


def python_findings(path, data):
    text = _plain_text(data)
    try:
        tree = ast.parse(data, filename=path) if text is None else python_source.parse(text, filename=path)
    except (SyntaxError, UnicodeError):
        return []
    nodes = tuple(python_source.walk(tree))
    skip_names = {"skip", "skipIf", "skipUnless", "SkipTest"}
    aliases, modules = set(), {"unittest", "pytest"}
    for node in nodes:
        if isinstance(node, ast.Import):
            modules.update(item.asname or item.name for item in node.names if item.name in modules)
        elif isinstance(node, ast.ImportFrom) and node.module in {"unittest", "pytest"}:
            aliases.update(item.asname or item.name for item in node.names if item.name in skip_names)
    findings = []
    for node in nodes:
        if not isinstance(node, (ast.Call, ast.Raise)):
            continue
        callee = node.func if isinstance(node, ast.Call) else node.exc
        while isinstance(callee, ast.Call):
            callee = callee.func
        name = callee.attr if isinstance(callee, ast.Attribute) else callee.id if isinstance(callee, ast.Name) else None
        if (name == "skipTest" or isinstance(callee, ast.Name) and name in aliases
                or isinstance(callee, ast.Attribute) and name in skip_names
                and isinstance(callee.value, ast.Name) and callee.value.id in modules):
            findings.append(f"line {node.lineno}: local {name} bypasses {POLICY}")

    functions = [node for node in nodes if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
                 and node.name.startswith("test")]

    def body_nodes(function):
        pending = list(function.body)
        while pending:
            node = pending.pop()
            yield node
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
                pending.extend(ast.iter_child_nodes(node))

    for function in functions:
        for node in body_nodes(function):
            if (isinstance(node, ast.Return) and node not in function.body
                    and (node.value is None or isinstance(node.value, ast.Constant) and node.value.value is None)):
                findings.append(f"line {node.lineno}: silent test return bypasses {POLICY}")
    return sorted(set(findings))
