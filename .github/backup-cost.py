"""Measure the same app with and without the dormant age entry points."""
from pathlib import Path
import json
import re
from statistics import median
import subprocess
import sys
import time
import zipfile


OUT = Path("target/measurement")
APP = "com.flectar.mail"
BUILDS = ("base", "age")


def sizes(build, platform):
    folder = OUT / build
    if platform == "linux":
        data = (folder / "flectar-mail").read_bytes()
        print(build, "scrypt marker", b"age-encryption.org/v1/scrypt" in data)
        return {name: (folder / name).stat().st_size
                for name in ("flectar-mail", "app.deb", "app.AppImage")}
    path = folder / "app.apk"
    result = {"app.apk": path.stat().st_size}
    with zipfile.ZipFile(path) as apk:
        for lib in ("libflectar_mail_android.so", "libflectar_mail_android_look.so"):
            item = apk.getinfo("lib/arm64-v8a/" + lib)
            print(build, lib, "scrypt marker", b"age-encryption.org/v1/scrypt" in apk.read(item))
            result[lib] = item.file_size
            result[lib + " compressed"] = item.compress_size
    return result


def compare(unit, measurements):
    for name in measurements["base"][0]:
        base, age = [[entry[name] for entry in measurements[b]] for b in BUILDS]
        print(f"{unit} {name} base={base} age={age} base_median={median(base)} "
              f"age_median={median(age)} delta={median(age) - median(base):+}", flush=True)


def linux_memory(build):
    path = OUT / build / "sample.json"
    subprocess.run([
        sys.executable, "scripts/benchmark-normal-startup.py",
        "--binary", OUT / build / "flectar-mail", "--rounds", "1",
        "--profile-cache-dir", "resources/benchmarks/warm-cache",
        "--sample-seconds", "5.5", "--sample-interval", "0.05",
        "--output", path,
    ], check=True, timeout=60)
    run = json.loads(path.read_text())["runs"][0]
    if any(s["resources"]["swap_kib"] for s in run["resource_samples"]):
        raise RuntimeError("Swapped samples cannot be compared")
    return {
        "pss": run["idle"]["pss_kib"],
        "anon": run["idle"]["pss_anon_kib"],
        "rss": run["idle"]["rss_kib"],
        "sampled_peak_pss": run["sampled_peak"]["pss_kib"],
        "sampled_peak_rss": run["sampled_peak"]["rss_kib"],
    }


def adb(*args):
    return subprocess.check_output(["adb", *args], text=True, timeout=150).strip()


def android_pss(text):
    pids = re.findall(r"MEMINFO in pid (\d+) \[(.*?)\]", text)
    if len(pids) != 1 or pids[0][1] != APP:
        raise RuntimeError("Expected the foreground app's memory report: " + text[:1600])
    total = re.search(r"^\s*TOTAL(?: PSS)?:\s*([0-9]+)", text, re.M)
    if not total or not int(total[1]):
        raise RuntimeError("No PSS sample: " + text[:1600])
    result = {"pss": int(total[1])}
    for metric in ("Native Heap", "Java Heap", "Code", "TOTAL RSS", "TOTAL SWAP PSS"):
        match = re.search(metric + r":\s*([0-9]+)", text)
        if match:
            result[metric] = int(match[1])
    return result


def android_memory(build):
    adb("shell", "am", "force-stop", APP)
    status = adb("install", "-r", "-t", OUT / build / "app.apk")
    if "Success" not in status or "Success" not in adb("shell", "pm", "clear", APP):
        raise RuntimeError("Fresh profile setup failed: " + status)
    adb("logcat", "-c")
    launch = adb("shell", "am", "start", "-W", "-a", "android.intent.action.MAIN",
                 "-c", "android.intent.category.LAUNCHER", "-n", APP + "/.IconOrange")
    print(build, launch, flush=True)
    if not re.search(r"Status:\s*ok", launch):
        raise RuntimeError(launch)
    time.sleep(5.5)
    sample = android_pss(adb("shell", "dumpsys", "meminfo", "-s", APP))
    windows = adb("shell", "dumpsys", "window", "displays")
    focus = [line.strip() for line in windows.splitlines() if "mCurrentFocus=" in line]
    if not any(APP + "/" in line for line in focus):
        activities = adb("shell", "dumpsys", "activity", "activities")
        resumed = [line.strip() for line in activities.splitlines()
                   if re.search(r"^\s*(?:top|m)?ResumedActivity[=:]", line)]
        if not any(APP + "/" in line for line in resumed):
            raise RuntimeError(f"Mail did not stay in the foreground: {focus}, {resumed}")
    return sample


def report_launch_failure():
    # Collect diagnostics before the emulator is shut down, on this empty test profile.
    for args in [
        ("shell", "dumpsys", "activity", "exit-info", APP),
        ("logcat", "-d", "-b", "crash", "-t", "100"),
        ("logcat", "-d", "-t", "120", "flectar-mail:V", "AndroidRuntime:E",
         "ActivityTaskManager:I", "NativeActivity:V", "libc:F", "*:S"),
    ]:
        try:
            print(adb(*args)[-12000:], flush=True)
        except subprocess.SubprocessError as error:
            print(error, flush=True)


def main(platform, task):
    if task == "size":
        compare("bytes", {build: [sizes(build, platform)] for build in BUILDS})
        return
    read = linux_memory if platform == "linux" else android_memory
    if platform == "android":
        abis = adb("shell", "getprop", "ro.product.cpu.abilist")
        print("Android emulator API", adb("shell", "getprop", "ro.build.version.sdk"), flush=True)
        print("Android emulator ABIs", abis, flush=True)
        if "arm64-v8a" not in abis.split(","):
            raise RuntimeError("Image lacks ARM64 translation")
        adb("shell", "wm", "dismiss-keyguard")
        if task == "smoke":
            print("Baseline launch", read("base"), flush=True)
            return
    # Warm up both executables before alternating their order in each pair.
    for build in BUILDS:
        print("Warm-up", build, read(build), flush=True)
    samples = {build: [] for build in BUILDS}
    for pair in range(6):
        for build in BUILDS if pair % 2 == 0 else reversed(BUILDS):
            sample = read(build)
            print(pair + 1, build, sample, flush=True)
            samples[build].append(sample)
    compare("KiB", samples)


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except Exception:
        if sys.argv[1] == "android" and sys.argv[2] != "size":
            report_launch_failure()
        raise
