"""Runs the pantry from the command line."""

import sys

from pantry import Pantry, stock
from pantry.kitchen import Oven, Stove


def main(argv: list[str]) -> int:
    pantry = Pantry([Stove(), Oven()])
    stock(pantry, argv[1:])
    pantry.cook("boil")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
