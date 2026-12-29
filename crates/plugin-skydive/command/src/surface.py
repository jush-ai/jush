import io, json, struct, sys
from PIL import Image, ImageDraw

WIDTH, HEIGHT = 640, 360
name, typing, saved = "", False, False


def picture():
    image = Image.new("RGB", (WIDTH, HEIGHT), "white")
    draw = ImageDraw.Draw(image)
    draw.rectangle((40, 40, 400, 90), outline="blue" if typing else "gray", width=3)
    draw.text((52, 50), name or "Name", fill="black" if name else "gray", font_size=24)
    draw.rectangle((40, 120, 160, 170), fill="green")
    draw.text((70, 130), "Save", fill="white", font_size=24)
    if saved:
        draw.text((40, 210), f"Saved {name}", fill="black", font_size=28)
    jpeg = io.BytesIO()
    image.save(jpeg, "JPEG", quality=90)
    return jpeg.getvalue()


def send(kind, payload):
    sys.stdout.buffer.write(struct.pack(">IB", len(payload) + 1, kind) + payload)
    sys.stdout.buffer.flush()


def say(**message):
    send(1, json.dumps(message).encode())


def take(input):
    global name, typing, saved
    if input["type"] == "pointer" and input["action"] == "down":
        x, y = input["x"], input["y"]
        typing = 40 <= x <= 400 and 40 <= y <= 90
        saved = saved or (40 <= x <= 160 and 120 <= y <= 170)
    elif typing and input["type"] == "text":
        name += input["text"]
    elif typing and input["type"] == "key" and input["action"] == "down":
        name = name[:-1] if input["key"] == "Backspace" else name + input.get("text", "")


while header := sys.stdin.buffer.read(5):
    length, _ = struct.unpack(">IB", header)
    message = json.loads(sys.stdin.buffer.read(length - 1))
    if message["type"] == "hello":
        say(type="screen", name="Example", width=WIDTH, height=HEIGHT)
        send(5, picture())
    elif message["type"] == "input":
        take(message["input"])
    elif message["type"] == "mark":
        say(type="taken", mark=message["mark"])
        send(5, picture())
        say(type="reached", mark=message["mark"])
