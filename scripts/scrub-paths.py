#!/usr/bin/env python3
"""Замінити в бінарних файлах пакета шлях до домашнього каталогу збирача рядком тієї
самої довжини (Фаза 14.U): у бібліотеках FFmpeg він є в рядку налаштувань збірки
(`--prefix=…`), а пакет публікується. Довжина зберігається, тож файл лишається
коректним; на macOS підпис ставиться вже після заміни.

Використання: scrub-paths.py ШЛЯХ ФАЙЛ...
"""
import sys


def neutral(path: bytes) -> bytes:
    # /home/andy → /home/xxxx; інший корінь — /xxxx… тієї самої довжини.
    for root in (b"/home/", b"/Users/"):
        if path.startswith(root) and len(path) > len(root):
            return root + b"x" * (len(path) - len(root))
    return b"/" + b"x" * (len(path) - 1)


def main() -> int:
    if len(sys.argv) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    path = sys.argv[1].rstrip("/").encode()
    if len(path) < 2:
        print("шлях закороткий", file=sys.stderr)
        return 2
    repl = neutral(path)
    assert len(repl) == len(path)
    for name in sys.argv[2:]:
        with open(name, "rb") as f:
            data = f.read()
        n = data.count(path)
        if n:
            with open(name, "wb") as f:
                f.write(data.replace(path, repl))
            print(f"  {name}: замінено {n}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
