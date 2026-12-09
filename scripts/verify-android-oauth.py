#!/usr/bin/env python3
"""Reject invalid bundled Android OAuth IDs without printing configuration values.

Preview APKs may omit either provider. Production builds require Microsoft's.
Google's stays optional: Google finds the Cloud project for an Android app from
its signing certificate, so a bundled Google ID only opens sign-in through
Flectar Mail's own project, and copies signed with another key need none. Local
validation cannot establish that an app is registered or that consent is allowed.
"""
import argparse
import os
import re
import sys


def verify(environment, production=False):
    for provider, variable in (
        ("Google", "FLECTAR_GOOGLE_ANDROID_CLIENT_ID"),
        ("Microsoft", "FLECTAR_MICROSOFT_ANDROID_CLIENT_ID"),
    ):
        value = environment.get(variable, "").strip()
        if not value:
            if production and provider == "Microsoft":
                raise ValueError(f"Production Android build requires {variable}.")
            continue
        if provider == "Microsoft":
            valid = (
                re.fullmatch(r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", value)
                and value != "00000000-0000-0000-0000-000000000000"
            )
        else:
            valid = (
                re.fullmatch(r"[^\s]+\.apps\.googleusercontent\.com", value)
                and not value.lower().startswith("test.")
            )
        if not valid:
            raise ValueError(
                f"{variable} is not a valid {provider} application ID. "
                "Use a real app registration, or omit it to build without bundled sign-in."
            )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--production", action="store_true")
    args = parser.parse_args()
    try:
        verify(os.environ, args.production)
    except ValueError as error:
        print(error, file=sys.stderr)
        sys.exit(1)
