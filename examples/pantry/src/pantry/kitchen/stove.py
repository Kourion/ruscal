from abc import ABC, abstractmethod

import yaml  # imported, nothing in it called


class Appliance(ABC):
    def __init__(self, name: str):
        self.name = name

    @abstractmethod
    def heat(self, level: int) -> None: ...


class Stove(Appliance):
    def __init__(self):
        super().__init__("stove")

    def heat(self, level: int) -> None:
        print(f"{self.name} at {level}")


class Oven(Appliance):
    def __init__(self):
        super().__init__("oven")

    def heat(self, level: int) -> None:
        self.preheat()

    def preheat(self) -> None:
        print("preheating")


def warm(thing) -> None:
    thing.preheat()
