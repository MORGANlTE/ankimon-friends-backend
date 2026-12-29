// THIS WILL BE IMPORTANT FOR THE ADDON!
import hashlib

def solve_pow(challenge: str, difficulty_bits: int) -> str:
    full_bytes, rem_bits = divmod(difficulty_bits, 8)
    mask = (0xFF << (8 - rem_bits)) & 0xFF
    prefix = f"{challenge}:".encode()
    n = 0
    while True:
        nonce = str(n)
        digest = hashlib.sha256(prefix + nonce.encode()).digest()
        if all(b == 0 for b in digest[:full_bytes]) and (rem_bits == 0 or (digest[full_bytes] & mask) == 0):
            return nonce
        n += 1
