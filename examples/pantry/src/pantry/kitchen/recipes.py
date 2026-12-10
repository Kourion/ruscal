from .timer import Timer


def boil(pot):
    Timer(report_done).start()


def bake(pot):
    timer = Timer(lambda t: _season(t))
    timer.start()


def report_done(timer) -> None:
    print("done", timer)


def _season(timer) -> None:
    print("seasoned")


STEPS = {"boil": boil, "bake": bake}


def run(name: str, pot) -> None:
    STEPS[name](pot)
    for step in sorted(STEPS, key=lambda s: len(s)):
        print(step)
