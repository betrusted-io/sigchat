*** Comments ***
First-boot PDDB unlock through the real password UX (Robot Framework +
Renode).

Boots the standard xas-ci.resc machine with xas built under the
canonical `--features pddb-real,precursor`, then drives the first-boot
choreography of xous-core's emulation/tests/pddb-fs.robot: answer the
format prompt, type the PIN twice, let the PDDB format and mount. The
committed Renode keyrom (xous-core emulation/peripherals/keyrom.cs) is
a dump of a device provisioned with PIN `a`, so `a` is the only PIN
this machine accepts; no real PIN is ever typed here.

IMAGE REQUIREMENT: the wrapper bundles this robot's image with
`--feature pddb/smalldb` (an 8 MiB PDDB region on this kernel branch,
services/pddb/src/api.rs) so the unattended first-boot format takes
seconds of virtual time instead of erasing the full ~98 MiB region. A
smalldb image cannot read a full-size PDDB and vice versa; this image
is for the emulator only.

Success = `_|TT|_PDDB.MOUNTED,_|TE|_` reached through the password UX,
with `xas: store=PDDB (real)` present in the same console log (xas
attached to the real PDDB backend, not the mock fallback).

Run via:    tests/renode/run-renode-tests.sh xas-pddb-unlock.robot
(the wrapper builds the canonical ELF and re-bundles the image with
pddb/smalldb automatically; a canonical-image run would spend the
whole timeout in the full-size erase.)

Keyboard notes. The format prompt is a radio [Okay, Cancel] with the
cursor on the item row; Down x2 reaches the OK row (CR on the item
row only sets the payload), then CR submits. Each marker is logged
just BEFORE the modal gains focus, so a host-time grace period
precedes every injection, and delivery is verified through the
keyboard service's per-key `injecting key` echo.

Unlike pddb-fs.robot, the arrows do not go through the scan matrix
(Press Down / Release Down): that path has no echo, and the keyboard
service drops a press whose release lands before its next scan, which
happened under host load. The arrows are fed as ESC [ A / ESC [ B
bytes into the keyboard model's inject queue (writes to its UART_CHAR
register), the queued path the PIN takes; the keyboard service parses
them into arrow keys and echoes each one, so every key is verified
before the next.

The answer sequence is state independent: Up x3 (the cursor stops at
the first row), CR (payload = Okay), Down x2 (the OK row), CR
(submit). It is re-sent once if the password prompt does not follow,
which covers keys that arrived before the modal had focus. A CR that
lands on the Cancel row logs `PDDB format aborted by user`, registered
as a failing string.


*** Settings ***
Suite Setup                   Setup
Suite Teardown                Teardown
Test Teardown                 Test Teardown
Test Timeout                  10 minutes
Resource                      ${RENODEKEYWORDS}
Resource                      xas-ci-common.resource


*** Variables ***
# Virtual-time seconds. pddb-fs.robot budgets 600 for the smalldb
# format; the same margin is kept here.
${UART_TIMEOUT}               240
${FORMAT_TIMEOUT}             600
# The password prompt follows the format Okay within a virtual second
# when the answer lands; a short wait bounds the one retry.
${PROMPT_TIMEOUT}             30
# Marker-to-focus grace period (host time) before injecting.
${FOCUS_DELAY}                3s
${CREATE_SNAPSHOT_ON_FAIL}    False


*** Keywords ***
Inject Keys
    [Documentation]           The keyboard lives on the SoC machine; select it
    ...                       before every injection batch.
    [Arguments]               @{commands}
    Execute Command           mach set "SoC"
    FOR    ${command}    IN    @{commands}
        Execute Command       ${command}
        Sleep                 0.3s
    END

Inject Keys With Echo
    [Documentation]           Inject after the marker-to-focus grace period;
    ...                       verify delivery via the keyboard service's
    ...                       per-char 'injecting key' echo, with one
    ...                       re-injection retry.
    [Arguments]               @{commands}
    Sleep                     ${FOCUS_DELAY}
    Inject Keys               @{commands}
    ${ok}=                    Run Keyword And Return Status
    ...                       Wait For Line On Uart    injecting key    timeout=10
    IF    not ${ok}
        Log                   no injection echo; re-injecting once    WARN
        Inject Keys           @{commands}
        Wait For Line On Uart    injecting key    timeout=10
    END

Inject Arrow
    [Documentation]           Queue ESC [ <letter> in the keyboard model
    ...                       (UART_CHAR register writes) and wait for the
    ...                       keyboard service's echo of the parsed arrow
    ...                       (its code point in hex), with one retry.
    [Arguments]               ${letter}    ${code}
    ${ok}=                    Run Keyword And Return Status
    ...                       Inject Arrow Once    ${letter}    ${code}
    IF    not ${ok}
        Log                   no arrow echo; re-injecting once    WARN
        Inject Arrow Once     ${letter}    ${code}
    END

Inject Arrow Once
    [Arguments]               ${letter}    ${code}
    Inject Keys               sysbus.keyboard WriteDoubleWord 0x0 0x1b
    ...                       sysbus.keyboard WriteDoubleWord 0x0 0x5b
    ...                       sysbus.keyboard WriteDoubleWord 0x0 ${letter}
    Wait For Line On Uart     injecting key .*\\(${code}\\)    timeout=10    treatAsRegex=true

Answer Format Prompt With Okay
    [Documentation]           From any row: Up x3 to the first row, CR
    ...                       sets the Okay payload, Down x2 to the OK
    ...                       row, CR submits. See the header.
    Sleep                     ${FOCUS_DELAY}
    Inject Arrow              0x41    2191
    Inject Arrow              0x41    2191
    Inject Arrow              0x41    2191
    Inject Keys With Echo     sysbus.keyboard InjectLine ""
    Inject Arrow              0x42    2193
    Inject Arrow              0x42    2193
    Inject Keys With Echo     sysbus.keyboard InjectLine ""


*** Test Cases ***
Should Unlock The PDDB On First Boot
    Create Xas Ci Machine     xas-pddb-unlock
    # Baseline xas boot. build_store() logs the backend it attached to
    # before the worker starts, so the store line precedes the PIN
    # prompt rather than following the mount.
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: store=PDDB (real)
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     Requesting login password

    # Format prompt: radio [Okay, Cancel]. Arrows go through the inject
    # queue with per-key echoes, and the answer is re-sent once if the
    # password prompt does not follow (see the header).
    Wait For Line On Uart     _|TT|_PDDB.REQFMT,_|TE|_
    Register Failing Uart String    PDDB format aborted by user
    Answer Format Prompt With Okay
    ${ok}=                    Run Keyword And Return Status
    ...                       Wait For Line On Uart    _|TT|_ROOTKEY.BOOTPW,_|TE|_    timeout=${PROMPT_TIMEOUT}
    IF    not ${ok}
        Log                   no password prompt after the format Okay; re-answering once    WARN
        Answer Format Prompt With Okay
        Wait For Line On Uart    _|TT|_ROOTKEY.BOOTPW,_|TE|_
    END

    # PIN entry #1 (the prompt was awaited above)
    Inject Keys With Echo     sysbus.keyboard InjectLine "a"

    # press-any-key notification
    Wait For Line On Uart     _|TT|_PDDB.CHECKPASS,_|TE|_
    Inject Keys With Echo     sysbus.keyboard InjectLine ""

    # PIN entry #2 (confirm)
    Wait For Line On Uart     _|TT|_ROOTKEY.BOOTPW,_|TE|_
    Inject Keys With Echo     sysbus.keyboard InjectLine "a"

    # Unattended format, then mount
    Wait For Line On Uart     Erasing the PDDB region
    Wait For Line On Uart     PDDB mount operation finished successfully    timeout=${FORMAT_TIMEOUT}
    Wait For Line On Uart     _|TT|_PDDB.MOUNTED,_|TE|_    timeout=${FORMAT_TIMEOUT}

    Console Log Should Be Clean And Contain
    ...                       xas: store=PDDB (real)
    ...                       _|TT|_PDDB.MOUNTED,_|TE|_
