import functools
import logging

from .kitchen import recipes
from .kitchen.stove import Appliance
from .sync import fetch

log = logging.getLogger(__name__)


class Pantry:
    def __init__(self, appliances: list[Appliance]):
        self.appliances = appliances
        self.shelf: dict[str, int] = {}
        self.cleanups = []

    def cook(self, step: str) -> None:
        for appliance in self.appliances:
            appliance.heat(3)
        recipes.run(step, self)
        self.cleanups.append(self.tidy)
        self.cleanups.append(functools.partial(_helper, self))
        for cleanup in self.cleanups:
            cleanup()

    def tidy(self) -> None:
        log.info("tidy")

    @property
    def size(self) -> int:
        return len(self.shelf)


def stock(pantry: Pantry, items: list[str]) -> None:
    for item in items:
        pantry.shelf[item] = pantry.shelf.get(item, 0) + 1
    remote = fetch("https://example.org/stock")
    pantry.shelf.update(remote)


def restock(pantry):
    pantry.cook("bake")


def _helper(pantry: Pantry) -> None:
    log.debug("%d items", pantry.size)
