class Timer:
    def __init__(self, on_done):
        self.on_done = on_done

    def start(self) -> None:
        self.ring()

    def ring(self) -> None:
        self.on_done(self)
