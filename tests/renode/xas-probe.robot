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
Should Run Network Probe
    Create Xas Ci Machine     xas-probe
    Wait For Line On Uart     xas: starting
    Wait For Line On Uart     xas: worker started
    Wait For Line On Uart     probe: starting network reachability probe
    Wait For Line On Uart     probe: google-dns
    Wait For Line On Uart     probe: cloudflare-https
    Wait For Line On Uart     probe: signal-prod
    Wait For Line On Uart     probe: network probe done
    Console Log Should Be Clean And Contain
    ...                       probe: starting network reachability probe
    ...                       probe: network probe done
