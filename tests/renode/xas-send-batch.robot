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
Should Buffer Writes Commit And Abort
    Create Xas Ci Machine     xas-send-batch
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     probe-send-batch: starting
    Wait For Line On Uart     probe-send-batch: backend constructed
    Wait For Line On Uart     probe-send-batch: batch begin OK
    Wait For Line On Uart     probe-send-batch: 3 writes buffered
    Wait For Line On Uart     probe-send-batch: intra-batch read-through OK
    Wait For Line On Uart     probe-send-batch: commit OK
    Wait For Line On Uart     probe-send-batch: post-commit reads match
    Wait For Line On Uart     probe-send-batch: abort path OK
    Wait For Line On Uart     probe-send-batch: probe done
    Console Log Should Be Clean And Contain
    ...                       probe-send-batch: starting
    ...                       probe-send-batch: probe done
