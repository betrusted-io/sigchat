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
Should Boot With Perf Instrumentation Without Crashing
    Create Xas Ci Machine     xas-instrument-noise
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     Requesting login password
    Console Log Should Be Clean And Contain
    ...                       xas: worker started
    ...                       Requesting login password
