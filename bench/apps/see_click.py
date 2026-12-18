"""Target app for swoop-bench: a red button that appears where you least expect it.

It fills the screen with a dark window. Commands arrive on stdin, one per line, and
every event is printed on stdout with the wall-clock time it happened, so the
benchmark can measure "new thing on screen -> click" from outside Swoop.

Commands:
  show SEED            place a red button at a random spot (from SEED) now
  show_after MS SEED   the same, MS milliseconds from now
  hide                 hide the button
  warp X Y             move the pointer to X Y (where every trial starts)
  entry                show an empty text field
  text?                print the field's text
  quit

Events (T = time.time() when it happened, X Y = screen coordinates):
  ready W H
  shown T X Y          the button's center
  hidden
  warped X Y
  click T X Y          a press on the button
  miss T X Y           a press anywhere else
  entry X Y            the field's center
  text JSON            the field's text as a JSON string
"""

import json
import queue
import random
import sys
import threading
import time
import tkinter as tk

BUTTON_W, BUTTON_H = 180, 80
RED, GREEN = "#ff1a1a", "#18c964"

events: "queue.Queue[str]" = queue.Queue()


def emit(line: str) -> None:
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def read_stdin() -> None:
    for line in sys.stdin:
        events.put(line.strip())
    events.put("quit")


root = tk.Tk()
root.title("swoop-bench target")
W, H = root.winfo_screenwidth(), root.winfo_screenheight()
root.geometry(f"{W}x{H}+0+0")
root.configure(bg="#1d2029")
root.bind("<ButtonPress-1>", lambda e: emit(f"miss {time.time():.4f} {e.x_root} {e.y_root}")
          if e.widget is root else None)

button = tk.Button(root, text="GO", bg=RED, activebackground=RED, fg="white",
                   font=("Helvetica", 18, "bold"), relief="flat", bd=0,
                   highlightthickness=0)
center = (0, 0)


def pressed(e):
    emit(f"click {time.time():.4f} {e.x_root} {e.y_root}")
    button.configure(bg=GREEN, activebackground=GREEN)


button.bind("<ButtonPress-1>", pressed)

entry = tk.Entry(root, bg="#ffe600", font=("Helvetica", 20), relief="flat")


def show(seed: int) -> None:
    global center
    rng = random.Random(seed)
    # Keep clear of the screen edges and of the bottom-right corner, where Swoop's
    # own status window may sit.
    x = rng.randint(80, W - BUTTON_W - 80)
    y = rng.randint(80, int(H * 0.75) - BUTTON_H)
    button.configure(bg=RED, activebackground=RED)
    button.place(x=x, y=y, width=BUTTON_W, height=BUTTON_H)
    root.update()
    center = (x + BUTTON_W // 2, y + BUTTON_H // 2)
    emit(f"shown {time.time():.4f} {center[0]} {center[1]}")


def handle(cmd: str) -> bool:
    parts = cmd.split()
    if not parts:
        return True
    name = parts[0]
    if name == "show":
        show(int(parts[1]) if len(parts) > 1 else 1)
    elif name == "show_after":
        root.after(int(parts[1]), show, int(parts[2]) if len(parts) > 2 else 1)
    elif name == "hide":
        button.place_forget()
        entry.place_forget()
        root.update()
        emit("hidden")
    elif name == "warp":
        x, y = int(parts[1]), int(parts[2])
        root.event_generate("<Motion>", warp=True, x=x - root.winfo_rootx(), y=y - root.winfo_rooty())
        root.update()
        emit(f"warped {x} {y}")
    elif name == "entry":
        entry.delete(0, "end")
        ex, ey = W // 2 - 300, H // 2 - 30
        entry.place(x=ex, y=ey, width=600, height=60)
        root.update()
        emit(f"entry {ex + 300} {ey + 30}")
    elif name == "text?":
        emit("text " + json.dumps(entry.get()))
    elif name == "quit":
        root.destroy()
        return False
    return True


def poll() -> None:
    while True:
        try:
            cmd = events.get_nowait()
        except queue.Empty:
            break
        if not handle(cmd):
            return
    root.after(4, poll)


threading.Thread(target=read_stdin, daemon=True).start()
root.after(50, lambda: (root.update(), emit(f"ready {W} {H}"), poll()))
root.mainloop()
