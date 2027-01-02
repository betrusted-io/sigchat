*** Settings ***
Suite Setup                   Setup
Suite Teardown                Teardown
Test Teardown                 Test Teardown
Test Timeout                  10 minutes
Resource                      ${RENODEKEYWORDS}
Resource                      sigchat-ci-common.resource

*** Variables ***
${UART_TIMEOUT}               240
${FORMAT_TIMEOUT}             600
${PROMPT_TIMEOUT}             30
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
    Create Sigchat Ci Machine     sigchat-pddb-unlock
    Register Failing Uart String    worker: load_registered gave up
    Wait For Line On Uart     sigchat: starting
    Wait For Line On Uart     sigchat: store=PDDB (real)
    Wait For Line On Uart     sigchat: worker started
    Wait For Line On Uart     Requesting login password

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

    Inject Keys With Echo     sysbus.keyboard InjectLine "a"

    Wait For Line On Uart     _|TT|_PDDB.CHECKPASS,_|TE|_
    Inject Keys With Echo     sysbus.keyboard InjectLine ""

    Wait For Line On Uart     _|TT|_ROOTKEY.BOOTPW,_|TE|_
    Inject Keys With Echo     sysbus.keyboard InjectLine "a"

    Wait For Line On Uart     Erasing the PDDB region
    Wait For Line On Uart     PDDB mount operation finished successfully    timeout=${FORMAT_TIMEOUT}
    Wait For Line On Uart     _|TT|_PDDB.MOUNTED,_|TE|_    timeout=${FORMAT_TIMEOUT}
    Wait For Line On Uart     worker: load_registered: not registered yet

    Console Log Should Be Clean And Contain
    ...                       sigchat: store=PDDB (real)
    ...                       _|TT|_PDDB.MOUNTED,_|TE|_
