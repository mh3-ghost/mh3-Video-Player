from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

ROOT = Path(__file__).resolve().parent
# Draw at 2x and downsample, so every size in the .ico keeps clean edges.
SIZE = 2048


def vertical_gradient(size, top, bottom):
    """A smooth vertical gradient as an opaque RGB image."""
    strip = Image.new("RGB", (1, size[1]))
    pixels = strip.load()
    for y in range(size[1]):
        mix = y / (size[1] - 1)
        pixels[0, y] = tuple(
            round(a * (1 - mix) + b * mix) for a, b in zip(top, bottom)
        )
    return strip.resize(size, Image.BICUBIC)


def rounded_mask(size, box, radius):
    mask = Image.new("L", size, 0)
    ImageDraw.Draw(mask).rounded_rectangle(box, radius=radius, fill=255)
    return mask


def rounded_triangle(points, blur=26):
    """A triangle with softened, rounded tips as an alpha mask."""
    mask = Image.new("L", (SIZE, SIZE), 0)
    ImageDraw.Draw(mask).polygon(points, fill=255)
    mask = mask.filter(ImageFilter.GaussianBlur(blur))
    return mask.point(lambda value: min(255, round(value * 1.7)))


def draw_icon():
    image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))

    # ---- drop shadow -------------------------------------------------
    shadow = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(shadow).bitmap(
        (0, 0),
        rounded_mask(image.size, (120, 152, 1928, 1928), 430),
        fill=(4, 8, 14, 150),
    )
    image.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(90)))

    # ---- tile --------------------------------------------------------
    body = rounded_mask(image.size, (96, 96, 1952, 1952), 436)
    plate_color = vertical_gradient(image.size, (30, 37, 47), (10, 13, 18))
    tile = Image.new("RGBA", image.size, (0, 0, 0, 0))
    tile.paste(plate_color, (0, 0), body)
    image.alpha_composite(tile)

    # Hairline rim: brighter along the top, fading towards the bottom.
    rim_ring = ImageChops.subtract(
        body, rounded_mask(image.size, (102, 102, 1946, 1946), 430)
    )
    rim = Image.new("RGBA", image.size, (0, 0, 0, 0))
    rim.paste(vertical_gradient(image.size, (104, 128, 160), (38, 46, 58)), (0, 0), rim_ring)
    rim.putalpha(rim_ring.point(lambda v: round(v * 0.6)))
    image.alpha_composite(rim)

    # ---- glass sheen across the top ---------------------------------
    sheen = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(sheen).ellipse(
        (150, 70, 1898, 780), fill=(255, 255, 255, 30)
    )
    sheen = sheen.filter(ImageFilter.GaussianBlur(120))
    sheen.putalpha(Image.composite(sheen.getchannel("A"), Image.new("L", image.size, 0), body))
    image.alpha_composite(sheen)

    # ---- screen -----------------------------------------------------
    screen_box = (432, 596, 1616, 1452)
    screen_mask = rounded_mask(image.size, screen_box, 132)
    screen = Image.new("RGBA", image.size, (0, 0, 0, 0))
    screen.paste(vertical_gradient(image.size, (39, 48, 62), (21, 27, 36)), (0, 0), screen_mask)
    image.alpha_composite(screen)

    screen_rim = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(screen_rim).rounded_rectangle(
        screen_box, radius=132, outline=(112, 142, 182, 190), width=6
    )
    image.alpha_composite(screen_rim)

    # Thin top light on the screen edge.
    edge_light = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(edge_light).rounded_rectangle(
        screen_box, radius=132, outline=(255, 255, 255, 70), width=3
    )
    edge_light = edge_light.filter(ImageFilter.GaussianBlur(6))
    edge_light.putalpha(
        Image.composite(edge_light.getchannel("A"), Image.new("L", image.size, 0), screen_mask)
    )
    image.alpha_composite(edge_light)

    # ---- play mark --------------------------------------------------
    triangle = rounded_triangle(((846, 800), (846, 1210), (1236, 1005)), blur=14)

    glow = Image.new("RGBA", image.size, (0, 0, 0, 0))
    glow.paste((88, 152, 255, 80), (0, 0), triangle)
    glow = glow.filter(ImageFilter.GaussianBlur(55))
    image.alpha_composite(glow)

    drop = Image.new("RGBA", image.size, (0, 0, 0, 0))
    drop.paste((2, 5, 12, 170), (0, 12), triangle)
    drop = drop.filter(ImageFilter.GaussianBlur(16))
    image.alpha_composite(drop)

    play = Image.new("RGBA", image.size, (0, 0, 0, 0))
    play.paste(vertical_gradient(image.size, (158, 196, 255), (56, 118, 238)), (0, 0), triangle)
    inner = Image.new("RGBA", image.size, (0, 0, 0, 0))
    inner.paste(vertical_gradient(image.size, (255, 255, 255), (168, 205, 255)), (0, 0), triangle)
    ramp = Image.new("L", (1, SIZE))
    ramp_pixels = ramp.load()
    for y in range(SIZE):
        ramp_pixels[0, y] = round(120 * (1 - y / (SIZE - 1)))
    inner.putalpha(ImageChops.multiply(triangle, ramp.resize(image.size)))
    play.alpha_composite(inner)
    image.alpha_composite(play)

    # ---- progress line ----------------------------------------------
    bar = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(bar).rounded_rectangle(
        (842, 1286, 1206, 1322), radius=18, fill=(88, 152, 255, 190)
    )
    image.alpha_composite(bar)

    return image


def main():
    icon = draw_icon().resize((1024, 1024), Image.LANCZOS)
    icon.save(ROOT / "mh3-video-player-icon.png", optimize=True)
    icon.save(
        ROOT / "mh3-video-player-icon.ico",
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )


if __name__ == "__main__":
    main()
