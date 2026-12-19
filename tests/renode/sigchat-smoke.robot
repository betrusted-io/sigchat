*** Settings ***
Suite Setup                   Setup
Suite Teardown                Teardown
Test Teardown                 Test Teardown
Test Timeout                  10 minutes
Resource                      ${RENODEKEYWORDS}
Resource                      sigchat-ci-common.resource

*** Variables ***
${UART_TIMEOUT}               240
${CREATE_SNAPSHOT_ON_FAIL}    False

*** Test Cases ***
Should Boot And Run Sigchat
    Create Sigchat Ci Machine     sigchat-smoke
    Wait For Line On Uart     sigchat: starting
    Wait For Line On Uart     sigchat: worker started
    Wait For Line On Uart     Requesting login password
    Console Log Should Be Clean And Contain
    ...                       sigchat: starting
    ...                       sigchat: worker started
    ...                       Requesting login password
