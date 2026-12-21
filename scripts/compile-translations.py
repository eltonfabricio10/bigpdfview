#!/usr/bin/env python3
"""Compila po/<idioma>.po em <destino>/<idioma>/LC_MESSAGES/bigpdfview.mo.

Uso: scripts/compile-translations.py <diretório-destino>

Só biblioteca padrão do Python, para o lançamento e o pacote não
dependerem do gettext instalado. O formato .mo gerado é o padrão
do gettext e pode ser lido por qualquer ferramenta dele.
"""

import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PO = ROOT / "po"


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


def parse_po(text: str) -> dict:
    """msgid -> texto (formas plurais juntas com \\0), com cabeçalho."""
    entries = {}
    msgid = None
    plural = None
    forms = []
    current = None

    def flush():
        nonlocal msgid, plural, forms
        if msgid is not None and any(forms):
            key = msgid if plural is None else msgid + "\0" + plural
            entries[key] = "\0".join(forms)
        msgid, plural, forms = None, None, []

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


def write_mo(entries: dict, dest: Path) -> None:
    keys = sorted(entries)
    ids = b""
    texts = b""
    id_offsets = []
    text_offsets = []
    header_size = 28
    table_size = len(keys) * 8
    ids_start = header_size + table_size * 2
    for key in keys:
        raw = key.encode("utf-8")
        id_offsets.append((len(raw), ids_start + len(ids)))
        ids += raw + b"\0"
    texts_start = ids_start + len(ids)
    for key in keys:
        raw = entries[key].encode("utf-8")
        text_offsets.append((len(raw), texts_start + len(texts)))
        texts += raw + b"\0"
    out = struct.pack(
        "<7I", 0x950412DE, 0, len(keys), header_size, header_size + table_size, 0, 0
    )
    for length, offset in id_offsets:
        out += struct.pack("<2I", length, offset)
    for length, offset in text_offsets:
        out += struct.pack("<2I", length, offset)
    out += ids + texts
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(out)


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    dest_root = Path(sys.argv[1])
    linguas = (PO / "LINGUAS").read_text(encoding="utf-8").split()
    for lang in linguas:
        entries = parse_po((PO / f"{lang}.po").read_text(encoding="utf-8"))
        dest = dest_root / lang / "LC_MESSAGES" / "bigpdfview.mo"
        write_mo(entries, dest)
        print(f"{lang}: {len(entries)} entradas -> {dest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
