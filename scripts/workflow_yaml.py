"""Read the strict YAML subset that this repository's workflows use.

The workflow checks run on a bare runner Python, which has no YAML library. A
text search can miss a key that YAML allows in another spelling, such as
`"if": false` or `permissions: {contents: write}`. This reader accepts one
spelling only and raises `WorkflowSyntaxError` for everything else, so a check
never reports success on a file it did not understand.

Accepted:

- block mappings with plain, unique keys, indented two columns per level;
- block sequences, indented two columns below their key;
- single-line plain or quoted scalars, literal and folded block scalars;
- single-line flow sequences of scalars, such as `[sqlite, postgres]`.

Rejected: quoted keys, flow mappings, anchors, aliases, tags, merge keys,
escapes in double quotes, multi-line plain scalars, `|+` and `>+`, blank lines of
spaces in a block scalar, tabs, control characters, unusual line breaks, document
markers and a comment after a key that opens a block.

Every scalar is returned as text, so `false` and `"false"` read the same.
"""

import re

KEY = re.compile(r"([A-Za-z_][A-Za-z0-9_.-]*):(?= |$)")
BLOCK_SCALAR = re.compile(r"([|>])(-?)")
# Characters that YAML forbids, or that a YAML reader, GitHub or Python may treat
# as a line break or ignore.
UNSUPPORTED = re.compile(r"[\x00-\x09\x0b-\x1f\x7f-\x9f\u2028\u2029\ud800-\udfff\ufeff\ufffe\uffff]")


class WorkflowSyntaxError(ValueError):
    """The text is not in the accepted subset."""


def parse(text):
    """The document as nested dict, list, str and None values."""
    return _Reader(text).document()


class _Reader:
    def __init__(self, text):
        if found := UNSUPPORTED.search(text):
            self.fail(text.count("\n", 0, found.start()), "unsupported character")
        self.lines = text.split("\n")
        self.at = 0

    def fail(self, index, message):
        raise WorkflowSyntaxError(f"line {index + 1}: {message}")

    def document(self):
        if not self.skip_blank() or self.column() != 0:
            self.fail(self.at, "document must be a mapping")
        return self.mapping(0)

    def column(self):
        line = self.lines[self.at]
        return len(line) - len(line.lstrip(" "))

    def skip_blank(self):
        """Move to the next content line; False at the end of the text."""
        while self.at < len(self.lines):
            stripped = self.lines[self.at].strip(" ")
            if stripped and not stripped.startswith("#"):
                return True
            self.at += 1
        return False

    def mapping(self, column):
        result = {}
        while self.skip_blank() and self.column() == column:
            match = KEY.match(self.lines[self.at], column)
            if not match:
                self.fail(self.at, "expected a plain `key:`")
            if match[1] in result:
                self.fail(self.at, f"duplicate key {match[1]}")
            result[match[1]] = self.value(match.end(), column)
        if self.at < len(self.lines) and self.column() > column:
            self.fail(self.at, "unexpected indentation")
        return result

    def sequence(self, column):
        result = []
        while self.skip_blank() and self.column() == column and self.lines[self.at].startswith("- ", column):
            if KEY.match(self.lines[self.at], column + 2):
                # `- key: value` opens a mapping at the key's column.
                self.lines[self.at] = " " * (column + 2) + self.lines[self.at][column + 2:]
                result.append(self.mapping(column + 2))
            else:
                result.append(self.scalar(self.lines[self.at][column + 2:]))
                self.at += 1
        return result

    def value(self, start, column):
        text = self.lines[self.at][start:]
        if text.startswith(" ") and text.strip(" "):
            text = text[1:]
            if block := BLOCK_SCALAR.fullmatch(text):
                return self.block_scalar(block[1], block[2], column)
            result = self.flow_sequence(text) if text.startswith("[") else self.scalar(text)
            self.at += 1
            return result
        if text:
            self.fail(self.at, "trailing whitespace after a key")
        self.at += 1
        if not self.skip_blank() or self.column() <= column:
            return None
        # Any other indentation leaves content that the enclosing mapping rejects.
        nested = self.lines[self.at].startswith("- ", column + 2)
        return self.sequence(column + 2) if nested else self.mapping(column + 2)

    def block_scalar(self, style, chomp, column):
        self.at += 1
        body, base = [], None
        while self.at < len(self.lines):
            line = self.lines[self.at]
            if line and not line.strip(" "):
                self.fail(self.at, "a blank line in a block scalar may not hold spaces")
            if line:
                if self.column() <= column:
                    break
                base = self.column() if base is None else base
                if self.column() < base or style == ">" and self.column() != base:
                    self.fail(self.at, "uneven indentation in a block scalar")
            body.append(line[base:] if line else "")
            self.at += 1
        while body and not body[-1]:
            body.pop()
        if style == ">" and "" in body:
            self.fail(self.at - 1, "blank line in a folded scalar")
        text = ("\n" if style == "|" else " ").join(body)
        return text if chomp == "-" or not body else text + "\n"

    def flow_sequence(self, text):
        match = re.fullmatch(r"\[(.*)\](?: +#.*)?", text)
        if not match:
            self.fail(self.at, "unterminated flow sequence")
        items = [item.strip(" ") for item in match[1].split(",")] if match[1].strip(" ") else []
        for item in items:
            if re.search(r"[\[\]{}#]|:(?: |$)", item) or not item:
                self.fail(self.at, "flow sequences may hold only simple scalars")
        return [self.scalar(item) for item in items]

    def scalar(self, text):
        if text[:1] in {"'", '"'}:
            quote = text[0]
            match = re.fullmatch(r"'((?:[^']|'')*)'(?: +#.*)?" if quote == "'" else r'"([^"\\]*)"(?: +#.*)?', text)
            if not match:
                self.fail(self.at, "unsupported quoted scalar")
            return match[1].replace("''", "'") if quote == "'" else match[1]
        text = re.sub(r"(?:^| +)#.*$", "", text).rstrip(" ")
        if (not text or text[0] in " []{},&*!|>%@`?" or text[0] in "-:" and text[1:2] in {"", " "}
                or re.search(r":(?: |$)", text)):
            self.fail(self.at, f"unsupported scalar {text!r}")
        return text
