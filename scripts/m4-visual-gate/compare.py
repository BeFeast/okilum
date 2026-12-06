"""Image comparison and OCR assertions for the M4 visual gate."""
import re


# Images are normalized to 2 pixels per point. Permit low-amplitude raster
# noise, and cap both global noise and concentrated changes to small controls.
CHANNEL_DELTA = 8
REGION_FRACTION = 0.001
TILE_SIZE = 64
TILE_PIXELS = 40
SIZE = (1200, 720)


def open_rgb(path):
    from PIL import Image

    with Image.open(path) as image:
        if image.format != "PNG":
            raise ValueError(f"{path.name} is not a PNG")
        return image.convert("RGB")


def pixel_box(box):
    return tuple(round(n * 2) for n in box)


def compare(before, after, *, strict=False):
    """Return stats and a diff image. Resolution changes always fail."""
    from PIL import Image, ImageChops, ImageDraw

    resized = before.size != after.size
    if resized:
        size = tuple(map(max, zip(before.size, after.size)))
        left, right = (Image.new("RGB", size) for _ in range(2))
        left.paste(before)
        right.paste(after)
        before, after = left, right
    delta = ImageChops.difference(before, after)
    r, g, b = delta.split()
    mask = ImageChops.lighter(r, ImageChops.lighter(g, b)).point(
        lambda value: 255 if value > (0 if strict else CHANNEL_DELTA) else 0
    )
    changed = mask.histogram()[255]
    width, height = mask.size
    # A grid shifted by half a tile catches changes split across boundaries.
    peak = max(
        mask.crop((max(0, x), max(0, y), min(x + TILE_SIZE, width), min(y + TILE_SIZE, height)))
        .histogram()[255]
        for offset in (0, TILE_SIZE // 2)
        for x in range(-offset, width, TILE_SIZE)
        for y in range(-offset, height, TILE_SIZE)
    ) if changed else 0
    allowed = 0 if strict else int(width * height * REGION_FRACTION)
    failed = resized or changed > allowed or peak > TILE_PIXELS
    diff = Image.composite(Image.new("RGB", after.size, "#ff285d"), after.point(lambda n: n // 3), mask)
    if resized:
        ImageDraw.Draw(diff).rectangle((0, 0, width - 1, height - 1), outline="#ff285d", width=4)
    return {"changed_pixels": changed, "max_tile_pixels": peak, "allowed_pixels": allowed,
            "dimensions_changed": resized, "failed": failed}, diff


def clean(text):
    return str(text).casefold().replace("’", "'").replace("…", "...").strip()


def text_boxes(lines, phrase):
    """Normalized boxes for a label, also when Vision returns it within a line."""
    phrase = clean(phrase)
    matches = []
    for item in lines:
        line = clean(item["text"])
        for match in re.finditer(re.escape(phrase), line):
            scale = item["w"] / len(line)
            matches.append((item["x"] + scale * match.start(), item["y"], scale * len(phrase), item["h"]))
    return matches


def find_text(lines, phrase, *, required=True):
    matches = text_boxes(lines, phrase)
    if len(matches) == 1 or (matches and not required):
        return matches[0]
    if required:
        raise ValueError(f"Expected one visible label {phrase!r}; saw {len(matches)}")
    return None


def ordered(lines, labels, axis):
    positions = [find_text(lines, label)[axis] for label in labels]
    if any(a >= b for a, b in zip(positions, positions[1:])):
        raise ValueError(f"Incorrect visual order: {' → '.join(labels)}")


def toolbar(lines):
    start, project, pinned, search = (find_text(lines, label) for label in ("Everywhere", "Projects", "Pinned", "Search"))
    vaults = [box for box in text_boxes(lines, "OrchardVault") if box[0] < search[0]]
    if len(vaults) != 1 or not start[0] < vaults[0][0] < project[0] < pinned[0] < search[0]:
        raise ValueError("Incorrect toolbar order: Everywhere → vault → Projects → Pinned → Search")
    vault = vaults[0]
    if search[0] < 0.68:
        raise ValueError("Vault search is not on the right of the toolbar")
    if project[0] - (vault[0] + vault[2]) > 0.065 or pinned[0] - (project[0] + project[2]) > 0.075:
        raise ValueError("Vault and project do not form a breadcrumb")
    if not any("search orchardvault" in clean(line["text"]) for line in lines):
        raise ValueError("Search does not show the current vault scope")


def sidebar(lines, toolbar_height=44):
    ordered(lines, ("Areas", "Files"), 0)
    areas, files = (find_text(lines, label) for label in ("Areas", "Files"))
    # 'lines' describe the sidebar crop, beginning at the bottom of the toolbar.
    if max(areas[1], files[1]) * toolbar_height > 18 or abs(areas[1] - files[1]) > 0.12:
        raise ValueError("Areas and Files must share the first row directly below the toolbar")
    if any(clean(line["text"]).startswith("show hidden") for line in lines):
        raise ValueError("Unexpected header above the Areas and Files tabs")


def vault_menu(lines, many):
    ordered(lines, ("Recent in OrchardVault", "Switch vault", "Vault actions",
                    "Open folder", "Reveal vault in Finder", "Vault settings"), 1)
    find_text(lines, "Current")
    find_text(lines, "Unavailable")
    if find_text(lines, "Recent in OrchardVault")[1] > 0.07:
        raise ValueError("The vault menu must start with its recent section")
    switch = find_text(lines, "Switch vault")[1]
    actions = find_text(lines, "Vault actions")[1]
    rows = [box for i in range(1, 12) if (box := find_text(lines, f"Sample {i:02}", required=False))
            and switch < box[1] < actions]
    if many:
        overflow = find_text(lines, "All vaults")
        if len(rows) != 5 or not switch < overflow[1] < actions or not find_text(lines, "(12)", required=False):
            raise ValueError("With twelve vaults, show six rows and an All vaults (12) entry")
    elif len(rows) != 4 or find_text(lines, "All vaults", required=False):
        raise ValueError("The compact menu must show the five known vaults directly")


def vault_switcher(lines, filtered=False):
    ordered(lines, ("Switch vault", "Current vault"), 1)
    if not find_text(lines, "OrchardVault", required=False):
        raise ValueError("Vault switcher does not show the current vault")
    if filtered:
        results = find_text(lines, "Search results")[1]
        if (not any(box[1] < results for box in text_boxes(lines, "needle"))
                or not any(box[1] > results for box in text_boxes(lines, "Sample 11"))):
            raise ValueError("Vault search did not find the path-only match")
        if find_text(lines, "Sample 06", required=False):
            raise ValueError("Vault search still shows unrelated vaults")
    else:
        find_text(lines, "Unavailable")


def notes(lines, build):
    full = " ".join(clean(line["text"]) for line in lines)
    find_text(lines, "What's new")
    if "haven't been published" in full:
        raise ValueError("What's new reports unpublished release notes")
    published = any(clean(item["text"]) == f"0.1.{build}" for item in lines)
    local_history = find_text(lines, "From commit history", required=False)
    if not published and not local_history:
        raise ValueError("What's new did not render notes for the candidate build")


def tooltip(lines, image):
    name = find_text(lines, "C++", required=False)
    extension = find_text(lines, ".cpp")
    if (name is None or abs(name[0] - extension[0]) > 0.02
            or not 0 < extension[1] - name[1] < 0.075):
        raise ValueError("The C++ name must be directly above .cpp in the language tooltip")
    x, y = round(name[0] * image.width), round(name[1] * image.height)
    # A coloured language glyph occupies the left side of the approved card.
    glyph = image.crop((max(0, x - 90), max(0, y - 8), max(1, x - 9), y + 58))
    if sum(1 for red, green, blue in glyph.getdata()
           if max(red, green, blue) - min(red, green, blue) > 28) < 30:
        raise ValueError("No coloured language glyph beside the tooltip name")
