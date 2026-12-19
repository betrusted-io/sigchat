*** Settings ***
Suite Setup                   Setup
Suite Teardown                Teardown
Test Teardown                 Test Teardown
Test Timeout                  10 minutes
Resource                      ${RENODEKEYWORDS}
Resource                      xas-ci-common.resource

*** Variables ***
${UART_TIMEOUT}               120
${CREATE_SNAPSHOT_ON_FAIL}    False

*** Test Cases ***
Should Boot And Run Xas
    Create Xas Ci Machine     xas-smoke
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Console Log Should Be Clean And Contain
    ...                       xas: starting
    ...                       xas: worker started
