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
Should Probe PDDB Mount Poller
    Create Xas Ci Machine     xas-pddb-probe
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     probe-pddb: starting PDDB mount-poller probe
    Wait For Line On Uart     probe-pddb: connected to PDDB Mount Poller
    Wait For Line On Uart     probe-pddb: Poll
    Wait For Line On Uart     probe-pddb: probe done
    Console Log Should Be Clean And Contain
    ...                       probe-pddb: starting PDDB mount-poller probe
    ...                       probe-pddb: probe done
