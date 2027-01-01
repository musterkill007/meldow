"""python3 -I read.py <log> [still] [film] [stalls]: what a run of this trial has found, from the log of its Mac job.
`still` needs ffmpeg on PATH: it decodes the pictures that the viewer got and looks for the pointer in them. Not at the
start of a display: the pointer of the Mac is somewhere else then."""
import base64, json, re, subprocess, sys

STAMP = re.compile(r"^\ufeff?\d{4}-\d\d-\d\dT[\d:.]+Z ")
FFMPEG = ["ffmpeg", "-v", "error", "-f", "h264", "-i", "-", "-vsync", "0", "-pix_fmt", "gray"]


def parts(log):
    """[(name, lines)] in the order of the log."""
    out = []
    for line in open(log, encoding="utf-8", errors="replace"):
        line = STAMP.sub("", line.rstrip("\n"))
        if m := re.match(r"=== part \d+: (.*)", line):
            out.append((m[1].strip(), []))
        elif out:
            out[-1][1].append(line)
    return out


def cases(body):
    """The cases of a part on a still screen, with the pictures that the viewer got before the screen moved again."""
    out = []
    for line in body:
        if line.startswith("== "):
            out.append({"name": line[3:].strip(), "row": "", "groups": {}})
        elif not out:
            continue
        elif m := re.match(r"-- .*: 0 is ([\d.]+) s after midnight", line):
            out[-1]["zero"] = float(m[1])
        elif line.startswith("STILL "):
            out[-1]["row"] = line[6:]
        elif line.startswith("TIMES "):
            _, label, *times = line.split()
            out[-1]["groups"].setdefault(label, [[], []])[0] = [float(t) for t in times]
        elif line.startswith("VIDEO "):
            _, label, data = line.split(" ")
            out[-1]["groups"].setdefault(label, [[], []])[1].append(data)
        elif line.startswith("=== "):
            break
    return [case for case in out if case["row"]]


def pictures(case):
    """(milliseconds, is the pointer in it) of each picture. The arrow has about 40 dark points, and the window of the
    trial is white where the mouse of the PC moves."""
    for times, video in case["groups"].values():
        data = base64.b64decode("".join(video))
        if not data:
            continue
        head = subprocess.run([*FFMPEG, "-frames:v", "1", "-f", "image2pipe", "-c:v", "pgm", "-"], input=data, capture_output=True).stdout
        wide, high = map(int, head.split(maxsplit=3)[1:3])
        raw = subprocess.run([*FFMPEG, "-f", "rawvideo", "-"], input=data, capture_output=True).stdout
        for n, ms in enumerate(times[: len(raw) // (wide * high)]):
            frame = raw[n * wide * high : (n + 1) * wide * high]
            area = b"".join(frame[y * wide + 240 : y * wide + 940] for y in range(180, 540))
            yield ms, sum(map(area.count, range(60))) > 15


def still(body):
    print("  ms after the return of the network, for a start after its beginning")
    for case in cases(body):
        def ms(what):
            m = re.search(what + r" +(-?\d+)", case["row"])
            return int(m[1]) if m else None
        out = ms("pointer out")
        if case["name"].startswith("start"):
            print(f"  {case['name']:<20} pointer out of the video {out}, first picture after that {ms('next picture')}")
            continue
        seen = sorted(pictures(case))
        old = [at for at, there in seen if there]
        clean = [at for at, there in seen if not there and out is not None and at > out]
        first = f"{clean[0]:.0f}, {clean[0] - out:.0f} after that" if clean else f"none until the screen moved again, {ms('next picture')}"
        print(f"  {case['name']:<20} pointer into the video {ms('into the picture')}, out {out}; pictures {len(seen)}, with the pointer"
              f" {len(old)}, the last of them {f'{old[-1]:.0f}' if old else '-'}; first one without it {first}")


def changes(body):
    """What came from the screen while the pointer changed its place."""
    told = [(float(m[1]), m[2]) for line in body if (m := re.match(r"CAPTURE (\d+\.\d+) (.*)", line))]
    begins = [(c["zero"], c["name"]) for c in cases(body) if "zero" in c]
    rows, table = [], {}
    for at, line in told:
        if line.startswith("ASK"):
            way = "into" if "pointer into" in line else "out" if "pointer out" in line else None
            rows.append({"at": at % 86400, "way": way, "during": 0, "kept": 0, "done": None, "next": None, "goes": None})
        elif not rows:
            continue
        elif line.startswith("DONE"):
            rows[-1]["done"] = float(line.split()[1])
        elif line.startswith("SAMPLE status 0"):
            m = re.search(r"(meanwhile|later) ([\d.]+) ms after", line)
            if m[1] == "meanwhile":
                rows[-1]["during"] += 1
                rows[-1]["kept"] += ": KEPT" in line
            elif rows[-1]["next"] is None and rows[-1]["done"] is not None:
                rows[-1]["next"] = float(m[2]) - rows[-1]["done"]
        elif line.startswith("GOES") and rows[-1]["goes"] is None:
            rows[-1]["goes"] = float(line.split()[1])
    for row in rows:
        if row["way"]:
            near = min(begins, key=lambda b: abs(row["at"] - b[0] - (1.4 if b[1].startswith("start") else 0.)), default=(0, "-"))
            table.setdefault((re.sub(r" \d+$", "", near[1]), row["way"]), []).append(row)
    show = lambda rows, key: " ".join("-" if row[key] is None else f"{row[key]:.0f}" for row in rows)
    print("  changes of the pointer, ms after the request; next picture: ms after the product heard that it was done")
    for (case, way), these in table.items():
        print(f"  {case:<18} {way:<4} heard {show(these, 'done')} | pictures until then {show(these, 'during')}, kept {show(these, 'kept')}"
              f" | next picture {show(these, 'next')} | first to the encoder {show(these, 'goes')}")
    print(f"  new encoders: {sum('a new encoder' in line for _, line in told)}")


def film(body):
    """The long films, minute by minute."""
    rows = []
    def flush():
        for minute in range(0, 660, 60):
            these = [row for row in rows if minute <= row["at"] < minute + 60]
            if these:
                mean = lambda key: sum(row[key] for row in these) / len(these)
                print(f"  {minute:4} s: shown {mean('shown'):4.1f}/s, encoder {mean('encoder') / 1000:4.1f} ms, encoder to last packet"
                      f" {mean('pacer'):4.0f} ms, WindowServer {mean('server'):3.0f} %, longest gap {max(row['gap'] for row in these)} ms")
        rows.clear()
    for line in body:
        if line.startswith("RATES "):
            flush()
            print(f"  {line[6:line.find(':')]}")
        elif m := re.match(r"RATE \+(\d+) s: .* shown ([\d.]+), longest gap (\d+) ms", line):
            rows.append({"at": int(m[1]), "shown": float(m[2]), "gap": int(m[3]), "encoder": 0, "pacer": 0, "server": 0})
        elif rows and (m := re.search(r"encoder (\d+) us.*out of the pacer after (\d+)/", line)):
            rows[-1].update(encoder=int(m[1]), pacer=int(m[2]))
        elif rows and (m := re.search(r"WindowServer \(\d+\) (\d+) %", line)):
            rows[-1]["server"] = int(m[1])
    flush()


def stalls(body):
    print("  ms after the return of the network: picture / click / key / control connection")
    for line in body:
        if line.startswith('{"') and '"found"' in line:
            row = json.loads(line)
            found = row["found"]
            if "session" in found:
                back = [found.get(key) for key in ("picture_back_ms", "click_back_ms", "key_back_ms", "control_back_ms")]
                print(f"  {row['what']:<48} {found['session']:<8} {' / '.join('-' if ms is None else str(ms) for ms in back)}")


wanted = sys.argv[2:] or ["still", "film", "stalls"]
for name, body in parts(sys.argv[1]):
    print(f"== {name}: {'passed' if any(line.startswith('test result: ok') for line in body) else 'NOT passed'}")
    if "still" in wanted and any(line.startswith("STILL ") for line in body):
        still(body)
        changes(body)
    if "film" in wanted and any(line.startswith("RATES ") for line in body):
        film(body)
    if "stalls" in wanted and any(line.startswith('{"') and '"session"' in line for line in body):
        stalls(body)
