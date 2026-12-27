"""Gera assets/quadra.ico, assets/quadra.png e docs/icone.png. Uso: python assets/gerar_icone.py"""
from pathlib import Path
from PIL import Image, ImageDraw

RAIZ = Path(__file__).resolve().parent.parent
CORES = ["#3f8cff", "#e8622c", "#12a594", "#c65bd6"]  # mesma ordem dos motores
TAMANHOS = [16, 20, 24, 32, 40, 48, 64, 128, 256]


def icone(n):
    # Vão e margem em pixels inteiros: as bordas retas ficam nítidas em qualquer tamanho.
    vao = max(2, 2 * round(n * 0.04))
    margem = round(n * 0.03)
    lado = (n - vao) // 2 - margem
    k = 8
    img = Image.new("RGBA", (n, n))
    for i, (x, y) in enumerate([(0, 0), (1, 0), (1, 1), (0, 1)]):
        masc = Image.new("L", (lado * k, lado * k))
        d = ImageDraw.Draw(masc)
        fim = lado * k - 1
        d.rounded_rectangle((0, 0, fim, fim), max(1, lado * 0.1) * k, fill=255)
        # Só o canto de fora é bem arredondado.
        r = round(lado * 0.52 * k)
        cx, cy = (fim - r if x else 0), (fim - r if y else 0)
        d.rectangle((cx, cy, cx + r, cy + r), fill=0)
        ex, ey = (fim - 2 * r if x else 0), (fim - 2 * r if y else 0)
        d.pieslice((ex, ey, ex + 2 * r, ey + 2 * r), 0, 360, fill=255)
        masc = masc.resize((lado, lado), Image.BOX)
        cor = Image.new("RGBA", (lado, lado), CORES[i])
        cor.putalpha(masc)
        img.paste(cor, (n // 2 + vao // 2 if x else margem, n // 2 + vao // 2 if y else margem))
    return img


todos = [icone(n) for n in TAMANHOS]
todos[-1].save(RAIZ / "assets/quadra.ico", sizes=[(n, n) for n in TAMANHOS], append_images=todos[:-1], bitmap_format="bmp")
todos[-1].save(RAIZ / "assets/quadra.png", optimize=True)
todos[-1].save(RAIZ / "docs/icone.png", optimize=True)
