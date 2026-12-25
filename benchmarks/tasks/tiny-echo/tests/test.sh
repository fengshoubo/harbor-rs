#!/bin/sh
set -e
mkdir -p /logs/verifier
if [ -f /app/hello.txt ] && grep -q "hello harbor" /app/hello.txt; then
    echo "1" > /logs/verifier/reward.txt
else
    echo "0" > /logs/verifier/reward.txt
fi
