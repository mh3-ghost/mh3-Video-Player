from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter


ROOT = Path(__file__).resolve().parent
SIZE = 1024


def draw_icon():
    image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    shadow = Image.new("RGBA", image.size, (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle(
        (45, 61, 979, 979), radius=224, fill=(0, 0, 0, 125)
    )
    image.alpha_composite(shadow.filter(ImageFilter.GaussianBlur(38)))

    mask = Image.new("L", image.size, 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (28, 28, 971, 971), radius=226, fill=255
    )
    background = Image.new("RGBA", image.size, (0, 0, 0, 0))
    pixels = background.load()
    for y in range(SIZE):
        mix = y / (SIZE - 1)
        color = tuple(
            round(top * (1 - mix) + bottom * mix)
            for top, bottom in zip((39, 59, 63), (18, 31, 37))
        )
        for x in range(SIZE):
            pixels[x, y] = (*color, 255)
    background.putalpha(mask)
    image.alpha_composite(background)

    draw = ImageDraw.Draw(image)
    draw.rounded_rectangle(
        (29, 29, 970, 970), radius=225, outline=(92, 194, 184, 255), width=9
    )

    draw.rounded_rectangle(
        (148, 206, 876, 818), radius=110, fill=(237, 246, 242, 255)
    )
    draw.rounded_rectangle(
        (195, 253, 829, 771), radius=76, fill=(31, 51, 56, 255)
    )

    coral = (255, 117, 92, 255)
    for x in (260, 365, 470, 575, 680, 785):
        draw.rounded_rectangle((x, 278, x + 52, 302), radius=12, fill=coral)
        draw.rounded_rectangle((x, 722, x + 52, 746), radius=12, fill=coral)

    draw.rounded_rectangle(
        (248, 336, 776, 688), radius=57, fill=(43, 197, 185, 255)
    )
    draw.rounded_rectangle(
        (248, 336, 776, 688), radius=57, outline=(114, 238, 219, 255), width=8
    )

    draw.polygon(
        ((430, 402), (430, 622), (618, 512)), fill=(246, 251, 248, 255)
    )
    draw.rounded_rectangle(
        (356, 649, 668, 666), radius=8, fill=(255, 117, 92, 255)
    )

    return image


def main():
    icon = draw_icon()
    icon.save(ROOT / "mh3-video-player-icon.png", optimize=True)
    icon.save(
        ROOT / "mh3-video-player-icon.ico",
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )


if __name__ == "__main__":
    main()
