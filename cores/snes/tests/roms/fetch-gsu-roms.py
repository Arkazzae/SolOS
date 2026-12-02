#!/usr/bin/env python3
"""Fetch Krom's public GSU tests and author-provided reference pictures.

Requires Python/Pillow. Downloads stay outside Git; no commercial ROMs.
"""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from pathlib import Path
from urllib.request import urlopen
from PIL import Image
import io

COMMIT = "350b394e86ec5d62f600b5cbf64cdce3721bb6ef"
BASE = f"https://raw.githubusercontent.com/PeterLemon/SNES/{COMMIT}/CHIP/GSU/GSUTest"
# SHA-256 of the original .sfc and .png, respectively.
PINS = {
    "ADC": ("985792cf8b4ae9781e8414e78246a0784ded72ebcdba78ed7484f5982e142946", "faffd5dd192560b0bfe9b1a45897760d2692dc565fe46cbd9a01c953e5d8c1c0"),
    "ADD": ("1ccb785ce9de227572dc1a2e8753625d8225d4fbf37489f71d78cd06d568d460", "30ce90d907550e2789cecf095dffc7f235cb61ba3a953d4d33e4ce8280a5efba"),
    "AND": ("26379f858df03313b9268427c563e1a75d3f953b211916490f895c6bbd4d9b95", "5af652cf2a803a3178882cf68fa52b3a33c3599c259ac5c15b07f347dc1b8c6c"),
    "ASR": ("bb0f31f976f7757854d2e78f49b5b597dec2517978f8a56d41a42460a3a5cc30", "b026873f87e9eb17f31cf713f657f2e56b7110819bcf8db29e5ccd355ff004be"),
    "BIC": ("08217e529bc8fa6aa0f3da0233458997c79b8e17d308c7fe6607bbe95b29501a", "95bbb43d168ba998cf63a6a5b6e6f14dcf1c635b51f3f2a66fcac2beda1f827a"),
    "CACHEINJECT": ("d74e5619663fdf209bc4e8f4108da769dfe9f317a4f36eaa013f21562e2a75df", "ec719335ea195f2568880306d46c8a4b712dd3d3cc9ef2011515c5692cd415da"),
    "CMP": ("67c787d4a11ac58fb70adae5de9a02137faaee119fab71e05865a934ad5e614f", "b23d07c5a88491c31edb6a93143a747db23792e7c712bb20d0d45599be2a8df9"),
    "DEC": ("907e529d4f5e26fcce3fe1b709e1daa81c1e6b98a76248b2bbe212c1d46c9020", "0250d6a92f4acce5181e82517433f79595ab205e1ad0efd8492accc98972e538"),
    "DIV2": ("d9183540cbd8c36cf621189fec1aae8b1c9580f4a6de4c8e9ce11fc68ccca27b", "dab231620312aa9bdf9081bf630b3909993f77fb823767e44c819d671b52a91a"),
    "FMULT": ("8b82b3219dc71b9b087511f8b83dcca990571910f15e24c1258a62384a5818cc", "f28c24181b048500fe80361678300afc4068b200c07c03d06bc5576b752b2c89"),
    "HIB": ("acec35771a834ee6967f08fba0363a1740616752f92dcecf255f12c459c60665", "3b68d8eb038b49f7ce537407ec9e2209b109bf82c6c8c11ca59552c25df67bcc"),
    "IBT": ("e00a40dfb32b45e63dc892ababd935189b81bda70cd5d614abfcf92ef210bd1a", "1694d81b008780b968b790915a3a5384c1453d03b5109e5165ac774cd4bdf973"),
    "INC": ("e79a508570cbc3f6377270df43ed153dbe8dd54923a92015f5c1a40ce295cab3", "9163d6da601884b27737eaec0d119beb893a34f287c60596f558a626020d6167"),
    "IWT": ("bf91d835dfdb2579b72f0f57946130bfea797c4264bb93684d618b2a975279d4", "58ec0e9bb307f9b7a457991662271053d8acd5e04c60abd504bfce2d314c954b"),
    "LMULT": ("eb2c24fdd206a1b757a41da3ab2683045901c83cbbd2862f4ca09ecca1a6432f", "9e3dcf232106629ad869c8edc500bc6ba729d91cfb6d4becea7d8e1ade3c8fe3"),
    "LOB": ("8e32fa8a21a411553373dae4fa04cafbe065a8d66920e7011045cfd1e15ca906", "80cf1b2927c23b30a3489133de9e20e2ca1ba338e10cc0656302cd31530de4db"),
    "LSR": ("d9895a519d6806e130b184c9fd4340eac24b732ef19793d28667b17f6f5d9964", "54b1878f5ea03a8e51e668c3312ef3440b3cced0e659c454d0b2d265135b330e"),
    "MERGE": ("1c07529317c66fbed75fb3bcc2a21be050356974dfd5a2efe23e92ddad989280", "8da9269d40fa6c43868d28561c5db3352cbc2978185c77907c23cc8827142b4f"),
    "MOVE": ("463398ae02bdcdaafafc7778a8892d37a52098e4f085ba0d190880f15c9eb428", "7ad21f2c73d05aeaba9dfe1aee10cddd00ca2fa38eafd67bf55813f2c488c1c5"),
    "MOVES": ("8af62f4bfb03d2f1a1c974c2fbcfe9443b2864aaaff78b295c9f1eddc19e749d", "da6caa082a8c2a84e0640c31dd15ad928df315d1dd74a70436f52d59dab8dc38"),
    "MULT": ("1f085c681e7a13166628ab9ca8c54cde915a72f8b8099d100a3cfe2c5c3bb50f", "5611a9ae54b67314ed677b024340dbf74f58571bc06d073db688d9a177a337c9"),
    "NOT": ("9a8db6613ba00d9544f342e68895e68378ed6ea30554fd33eacb650d1a2c1eac", "429df346dce1469b8472195573103beb46c30e49cbd0a2e3ca25af61bfe45528"),
    "OR": ("98194438bd066e3995d58ea3e673c083db4227e05e4f7ff6fceb3204201446d6", "daf549e6a654f588365253ce3e69a67860f4f0f3ff33577f79d3e2184fabfaaf"),
    "ROL": ("3a1fa14475c817a534a4ef534af8e6eab33a14314c14f3820ad6738682b0a108", "7c86d01f32d4b111e01b9edfcba0bceb3b16379215d913e36dee0f1fbc166b2b"),
    "ROR": ("c3e622136cdc0f549b0e23464d393521e22f5cf4a0c86b559f9b779d7a678b93", "6e943072896ccd1a73f73c37024a25a60f5385cabfcba82cf06f129deebae519"),
    "SBC": ("1ec152bc9747c356027027a38e4ed6604666c4a2434f1f79120182239f160b13", "72a9bb10f31ea29a8da5677608e183cb275da38fa28166aaac0d2af5b7eb45d8"),
    "SEX": ("3a3b138316c31cf79f49a340532e93e7c9617ecd8ffcbccbc64f5313b66b2146", "06c6d25b983ad15954c8b46744cceb0bee15fc201b357445ec3434f8b48bd001"),
    "SUB": ("456d3efbb1b0e3237060cd85581e0f973e05e0d7ef19a34fc7fd85052f34ebc9", "ae748cbdfce0e96390bb415d1ea1246c88ebdc8365ea62623f5f0ba2868a0d97"),
    "SWAP": ("2aafc101d578dfd5c292e44b99baac18ac9141f5a23b12cc40ed99f736c22c03", "2f037cf7de808df5db392ab5b6c43bf9a4b0bab3ea108d1efd4a3b11525be891"),
    "UMULT": ("8c6640ca1ffcf93e7d8e425812fcc36fc133a51feca4cee3c39fdb8104e02fc6", "486e7d08e68906aed9afdc463c3a0faa67595c0a423c06c9569a3ae42c5a1bc7"),
    "XOR": ("3898c53fac2d8fa3005405ddf8434e7feb3856e076e5e677c33dbfde65ca50b2", "960bd5b1798f4cf09f5655577787b62b557493e40038aad28afb347f7de24d50"),
}
OUT = Path(__file__).resolve().parent / "gsu"


def fetch(item):
    name, hashes = item
    blobs = []
    for suffix, expected in zip(("sfc", "png"), hashes):
        with urlopen(f"{BASE}/{name}/GSU{name}.{suffix}", timeout=60) as response:
            data = response.read()
        if sha256(data).hexdigest() != expected:
            raise RuntimeError(f"GSU{name}.{suffix}: unexpected SHA-256")
        blobs.append(data)
    picture = Image.open(io.BytesIO(blobs[1])).convert("RGB")
    if picture.size != (256, 224):
        raise RuntimeError(f"{name}: unexpected reference size")
    expected = bytearray()
    for r, g, b in picture.get_flattened_data() if hasattr(picture, "get_flattened_data") else picture.getdata():
        pixel = (r >> 3) | ((g >> 3) << 5) | ((b >> 3) << 10)
        expected.extend(pixel.to_bytes(2, "little"))
    for suffix, data in [("sfc", blobs[0]), ("rgb555", expected)]:
        path = OUT / f"GSU{name}.{suffix}"
        temp = path.with_suffix(path.suffix + ".tmp")
        temp.write_bytes(data)
        temp.replace(path)
    return name


if __name__ == "__main__":
    OUT.mkdir(exist_ok=True)
    with ThreadPoolExecutor(max_workers=6) as pool:
        names = list(pool.map(fetch, PINS.items()))
    print(f"Fetched {len(names)} GSU ROMs and RGB555 reference pictures at {COMMIT}")
