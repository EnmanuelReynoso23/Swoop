"""A tiny desktop app for end-to-end tests.

A red button and a yellow text field appear at random positions. Every interaction
is appended to an output file so the test can check what Swoop actually did.
"""

import random
import sys
import time
import tkinter as tk

out_path = sys.argv[1]
seed = int(sys.argv[2]) if len(sys.argv) > 2 else 1
rng = random.Random(seed)


def log(line: str) -> None:
    with open(out_path, "a", encoding="utf-8") as fh:
        fh.write(f"{time.time():.3f} {line}\n")


root = tk.Tk()
root.title("Swoop E2E target")
root.geometry("1920x1080+0+0")
root.configure(bg="#2b2f3a")

button = tk.Button(
    root,
    text="PRESS",
    bg="#ff1a1a",
    activebackground="#ff1a1a",
    fg="white",
    font=("Helvetica", 18, "bold"),
    relief="flat",
    command=lambda: (log("clicked"), button.configure(bg="#18c964", activebackground="#18c964")),
)
bx, by = rng.randint(100, 1500), rng.randint(100, 450)
button.place(x=bx, y=by, width=180, height=80)

entry = tk.Entry(root, bg="#ffe600", font=("Helvetica", 20), relief="flat")
ex, ey = rng.randint(100, 1300), rng.randint(600, 950)
entry.place(x=ex, y=ey, width=400, height=60)
entry.bind("<Return>", lambda _e: log(f"typed:{entry.get()}"))

log(f"ready button={bx + 90},{by + 40} entry={ex + 200},{ey + 30}")
root.mainloop()
