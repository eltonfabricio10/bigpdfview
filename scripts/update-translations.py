#!/usr/bin/env python3
"""Atualiza as traduções do BigPDFView.

Extrai as strings originais em inglês de tr("..."), trf("...", ...)
e ntr("...", "...", ...) do código, regenera po/bigpdfview.pot e
funde nos po/<idioma>.po preservando o que já foi traduzido.

Uso:
  scripts/update-translations.py           # atualiza .pot e .po
  scripts/update-translations.py --check   # só confere, sem escrever

A conferência falha se algum idioma tiver entrada vazia, fuzzy,
marcador {nome} divergente do original, barra invertida literal
na tradução ou string fora do catálogo.
Só biblioteca padrão do Python; quem traduz pode usar Poedit ou
msgmerge normalmente sobre os mesmos arquivos.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "src"
PO = ROOT / "po"

CALL = re.compile(r'\b(tr|trf|ntr)\s*\(\s*"((?:[^"\\]|\\.)*)"')
NTR_PAIR = re.compile(
    r'\bntr\s*\(\s*"((?:[^"\\]|\\.)*)"\s*,\s*"((?:[^"\\]|\\.)*)"'
)
PLACEHOLDER = re.compile(r"\{([a-zA-Z_][a-zA-Z0-9_]*)\}")


def unescape(raw: str) -> str:
    # Uma passada só, da esquerda para a direita: replaces em cadeia
    # liam barra escapada seguida de "n" como barra + quebra de linha,
    # e a gravação seguinte acumulava uma barra a mais, que aparecia
    # na tela como barra invertida literal.
    out = []
    index = 0
    while index < len(raw):
        char = raw[index]
        if char == "\\" and index + 1 < len(raw):
            nxt = raw[index + 1]
            out.append({"n": "\n", "t": "\t", "r": "\r"}.get(nxt, nxt))
            index += 2
        else:
            out.append(char)
            index += 1
    return "".join(out)


def escape(text: str) -> str:
    return (
        text.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\t", "\\t")
    )


def extract() -> dict:
    """msgid -> msgid_plural ou None, na ordem em que aparecem."""
    found = {}
    for path in sorted(SRC.rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for match in CALL.finditer(text):
            msgid = unescape(match.group(2))
            found.setdefault(msgid, None)
        for match in NTR_PAIR.finditer(text):
            found[unescape(match.group(1))] = unescape(match.group(2))
    return found


def parse_po(text: str) -> dict:
    """msgid -> (msgid_plural ou None, [msgstr, ...], fuzzy)."""
    entries = {}
    msgid = None
    plural = None
    forms = []
    fuzzy = False
    current = None

    def flush():
        nonlocal msgid, plural, forms, fuzzy
        if msgid:
            entries[msgid] = (plural, forms, fuzzy)
        msgid, plural, forms, fuzzy = None, None, [], False

    def unquote(raw: str) -> str:
        raw = raw.strip()
        if raw.startswith('"') and raw.endswith('"'):
            raw = raw[1:-1]
        return unescape(raw)

    for line in text.splitlines():
        line = line.strip()
        if not line:
            flush()
            current = None
        elif line.startswith("#,") and "fuzzy" in line:
            fuzzy = True
        elif line.startswith("#"):
            continue
        elif line.startswith("msgid_plural"):
            plural = unquote(line[len("msgid_plural"):])
            current = "plural"
        elif line.startswith("msgid"):
            flush()
            msgid = unquote(line[len("msgid"):])
            current = "id"
        elif line.startswith("msgstr["):
            index = int(line.split("]")[0].split("[")[1])
            while len(forms) <= index:
                forms.append("")
            forms[index] = unquote(line.split(" ", 1)[1] if " " in line else '""')
            current = ("str", index)
        elif line.startswith("msgstr"):
            if not forms:
                forms.append("")
            forms[0] = unquote(line[len("msgstr"):])
            current = ("str", 0)
        elif line.startswith('"'):
            piece = unquote(line)
            if current == "id" and msgid is not None:
                msgid += piece
            elif current == "plural" and plural is not None:
                plural += piece
            elif isinstance(current, tuple):
                forms[current[1]] += piece
    flush()
    return entries


def header_of(text: str) -> str:
    head, _, _ = text.partition('\nmsgid "')
    if 'msgid ""' in text:
        end = text.find("\n\n")
        return text[: end + 2] if end != -1 else text
    return head + "\n\n"


def plural_count(header: str) -> int:
    match = re.search(r"nplurals=(\d+)", header)
    return int(match.group(1)) if match else 2


def render(header: str, strings: dict, existing: dict) -> str:
    count = plural_count(header)
    out = [header.rstrip("\n") + "\n"]
    for msgid, plural in strings.items():
        _, forms, _ = existing.get(msgid, (None, [], False))
        out.append("")
        out.append(f'msgid "{escape(msgid)}"')
        if plural:
            out.append(f'msgid_plural "{escape(plural)}"')
            for index in range(count):
                value = forms[index] if index < len(forms) else ""
                out.append(f'msgstr[{index}] "{escape(value)}"')
        else:
            value = forms[0] if forms else ""
            out.append(f'msgstr "{escape(value)}"')
    return "\n".join(out) + "\n"


def check(strings: dict) -> list:
    problems = []
    linguas = (PO / "LINGUAS").read_text(encoding="utf-8").split()
    for lang in linguas:
        text = (PO / f"{lang}.po").read_text(encoding="utf-8")
        entries = parse_po(text)
        for msgid, plural in strings.items():
            if msgid not in entries:
                problems.append(f"{lang}: falta entrada para {msgid!r}")
                continue
            _, forms, fuzzy = entries[msgid]
            if fuzzy:
                problems.append(f"{lang}: fuzzy pendente em {msgid!r}")
            expected = set(PLACEHOLDER.findall(msgid))
            if plural:
                expected |= set(PLACEHOLDER.findall(plural))
            for form in forms:
                if "\\" in form:
                    problems.append(
                        f"{lang}: barra invertida literal em {msgid!r}: {form!r}"
                    )
                if not form:
                    problems.append(f"{lang}: tradução vazia em {msgid!r}")
                elif set(PLACEHOLDER.findall(form)) != expected:
                    problems.append(
                        f"{lang}: marcadores divergem em {msgid!r}: {form!r}"
                    )
        for msgid in entries:
            if msgid not in strings:
                problems.append(f"{lang}: entrada obsoleta {msgid!r}")
    return problems


def main() -> int:
    strings = extract()
    print(f"{len(strings)} strings originais extraídas do código")
    if "--check" in sys.argv:
        problems = check(strings)
        for problem in problems:
            print("ERRO:", problem)
        print("conferência:", "OK" if not problems else f"{len(problems)} problema(s)")
        return 0 if not problems else 1

    pot_header = (
        "# BigPDFView translation template\n"
        "# Copyright (C) 2026 Elton Fabricio\n"
        "# This file is distributed under the same license as the BigPDFView package.\n"
        'msgid ""\nmsgstr ""\n'
        '"Project-Id-Version: BigPDFView\\n"\n'
        '"Content-Type: text/plain; charset=UTF-8\\n"\n'
        '"Content-Transfer-Encoding: 8bit\\n"\n'
        '"Plural-Forms: nplurals=2; plural=(n != 1);\\n"\n'
    )
    (PO / "bigpdfview.pot").write_text(
        render(pot_header, strings, {}), encoding="utf-8"
    )
    (PO / "POTFILES").write_text(
        "\n".join(
            str(path.relative_to(ROOT)) for path in sorted(SRC.rglob("*.rs"))
        )
        + "\n",
        encoding="utf-8",
    )
    linguas = (PO / "LINGUAS").read_text(encoding="utf-8").split()
    for lang in linguas:
        path = PO / f"{lang}.po"
        text = path.read_text(encoding="utf-8")
        path.write_text(
            render(header_of(text), strings, parse_po(text)), encoding="utf-8"
        )
        print(f"po/{lang}.po atualizado")
    return 0


if __name__ == "__main__":
    sys.exit(main())
