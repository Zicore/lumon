"""Clean up the generated L artwork and export the application icons.

With Pillow installed, run this command from the repository root.

    python apps/desktop/assets/source/make_icon.py apps/desktop/assets/source/lumon-l.png apps/desktop/assets

Remove stray pixels outside the letter while preserving its shape and gradient.
Write `icon.ico` (16 to 256 px) for the executable and `lumon.png` (256 px)
for the window, header and Linux.
"""
import sys
from collections import deque
from PIL import Image, ImageFilter

source, out_dir = sys.argv[1], sys.argv[2]
im = Image.open(source).convert('RGBA')
w, h = im.size
alpha = im.getchannel('A')

# Find connected components on a smaller mask and discard small specks.
scale = 4
small = alpha.resize((w // scale, h // scale), Image.BILINEAR).point(lambda a: 255 if a > 96 else 0)
sw, sh = small.size
px = small.load()
seen = bytearray(sw * sh)
components = []
for y in range(sh):
    for x in range(sw):
        if px[x, y] and not seen[y * sw + x]:
            queue = deque([(x, y)])
            seen[y * sw + x] = 1
            pixels = []
            while queue:
                cx, cy = queue.popleft()
                pixels.append((cx, cy))
                for nx, ny in ((cx + 1, cy), (cx - 1, cy), (cx, cy + 1), (cx, cy - 1)):
                    if 0 <= nx < sw and 0 <= ny < sh and px[nx, ny] and not seen[ny * sw + nx]:
                        seen[ny * sw + nx] = 1
                        queue.append((nx, ny))
            components.append(pixels)
components.sort(key=len, reverse=True)
largest = len(components[0])
keep = Image.new('L', (sw, sh), 0)
kp = keep.load()
for pixels in components:
    if len(pixels) < largest * 0.02:
        continue
    for x, y in pixels:
        kp[x, y] = 255
print('Flächen', len(components), 'behalten', sum(1 for c in components if len(c) >= largest * 0.02))
# Expand the mask as it returns to full size to preserve the soft edges.
keep = keep.filter(ImageFilter.MaxFilter(5)).resize((w, h), Image.BILINEAR).point(lambda a: 255 if a > 0 else 0)
keep = keep.filter(ImageFilter.MaxFilter(9))
clean_alpha = Image.composite(alpha, Image.new('L', (w, h), 0), keep)
im.putalpha(clean_alpha)

# Crop to a square with a small margin for the taskbar.
box = clean_alpha.point(lambda a: 255 if a > 8 else 0).getbbox()
cx, cy = (box[0] + box[2]) / 2, (box[1] + box[3]) / 2
side = max(box[2] - box[0], box[3] - box[1]) * 1.08
crop = im.crop((round(cx - side / 2), round(cy - side / 2), round(cx + side / 2), round(cy + side / 2)))
master = crop.resize((1024, 1024), Image.LANCZOS)
master.resize((256, 256), Image.LANCZOS).save(f'{out_dir}/lumon.png', optimize=True)
sizes = [16, 20, 24, 32, 40, 48, 64, 256]
master.save(f'{out_dir}/icon.ico', sizes=[(s, s) for s in sizes])
print('fertig', box, side)
