-- Where the newest census round up to the end of an insert day measured from; '' when it is unknown or turned off.
SELECT toString(vantage) FROM rounds
WHERE toUInt16(toDate(finished, 'UTC')) <= {as_of:UInt16}
ORDER BY round DESC
LIMIT 1
