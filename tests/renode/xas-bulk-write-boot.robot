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
Should Boot Bulk-Write Image Through PDDB Service Registration
    Create Xas Ci Machine     xas-bulk-write-boot
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     Requesting login password
    Console Log Should Be Clean And Contain
    ...                       xas: worker started
    ...                       Requesting login password
