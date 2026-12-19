*** Settings ***
Suite Setup                   Setup
Suite Teardown                Teardown
Test Teardown                 Test Teardown
Test Timeout                  10 minutes
Resource                      ${RENODEKEYWORDS}
Resource                      xas-ci-common.resource

*** Variables ***
${UART_TIMEOUT}               240
${CREATE_SNAPSHOT_ON_FAIL}    False

*** Test Cases ***
Should Echo Bytes Through The On Target Stack
    Create Xas Ci Machine     xas-echo
    Register Failing Uart String    XAS-ECHO: msg-1 FAIL
    Register Failing Uart String    XAS-ECHO: msg-2 FAIL
    Register Failing Uart String    XAS-ECHO: msg-3 FAIL
    Register Failing Uart String    XAS-ECHO: bulk-8k FAIL
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     probe-echo: starting in-image TCP echo probe
    Wait For Line On Uart     XAS-ECHO: msg-1 PASS
    Wait For Line On Uart     XAS-ECHO: msg-2 PASS
    Wait For Line On Uart     XAS-ECHO: msg-3 PASS
    Wait For Line On Uart     XAS-ECHO: bulk-8k PASS
    Wait For Line On Uart     XAS-ECHO DONE: pass=4 fail=0
    Console Log Should Be Clean And Contain
    ...                       Network config acquired
    ...                       probe-echo: starting in-image TCP echo probe
    ...                       XAS-ECHO DONE: pass=4 fail=0
